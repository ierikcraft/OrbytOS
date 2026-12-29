use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_line_aa, fill_circle_aa, fill_rounded_rect, isqrt_u64, stroke_circle_subpixel,
    stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, memory::SpinLock, persist, thread, timer};

use crate::apps::browser_engine::{load_url, HtmlDoc, HISTORY_PATH};
use crate::apps::{AppAction, AppContext, AppId};
use crate::javakit::JsVal;
use crate::keysafe::{self, EntryKind};
use crate::orbit_engines::{self, JsEngineKind};
use crate::prefs;
use crate::script_engine::ScriptEngine;

#[path = "engine_picker.rs"]
mod engine_picker;
use engine_picker::{EnginePicker, PickerAction};
use crate::theme::{Theme, ThemeMode};

const TOOLBAR_H: i32 = 48;
const BOOKMARKS_H: i32 = 28;
const TAB_BAR_H: i32 = 28;
const JS_CONSOLE_H: i32 = 128;

const BOOKMARKS_PATH: &str = "/Users/orbyt/.orbit_bookmarks.txt";

const BOOKMARKS: [(&str, &str); 8] = [
    ("Inicio", "orbyt://home"),
    ("JavaKit", "orbyt://javakit"),
    ("Prueba JS", "orbyt://quickjs"),
    ("Example", "https://example.com"),
    ("Wikipedia", "https://es.wikipedia.org/wiki/Sistema_operativo"),
    ("YouTube", "https://www.youtube.com"),
    ("Hardware", "orbyt://hardware"),
    ("Archivos", "file:///Users/orbyt"),
];

fn load_bookmarks() -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Ok(raw) = fs::read_to_string(BOOKMARKS_PATH) {
        for line in raw.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if let Some((lbl, url)) = t.split_once('|') {
                if !url.trim().is_empty() {
                    out.push((String::from(lbl.trim()), String::from(url.trim())));
                }
            }
        }
    }
    if out.is_empty() {
        for &(lbl, url) in &BOOKMARKS {
            out.push((String::from(lbl), String::from(url)));
        }
    }
    out
}

fn save_bookmarks(list: &[(String, String)]) {
    let mut s = String::new();
    for (lbl, url) in list {
        let cl = lbl.replace(['|', '\n', '\r'], " ");
        let cu = url.replace(['|', '\n', '\r'], "");
        s.push_str(&format!("{}|{}\n", cl, cu));
    }
    let _ = fs::mkdir("/Users/orbyt");
    let _ = fs::write_file(BOOKMARKS_PATH, s.as_bytes());
    persist::mark_dirty();
}

fn record_history(url: &str, title: &str) {
    if url.is_empty() || url.starts_with("orbyt://history") {
        return;
    }
    let clean_url = url.replace(['|', '\n', '\r'], "");
    let clean_title = title.replace(['|', '\n', '\r'], " ");
    let mut lines: Vec<String> = fs::read_to_string(HISTORY_PATH)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if let Some(last) = lines.last() {
        let last_u = last.split_once('|').map(|(u, _)| u).unwrap_or(last.as_str());
        if last_u == clean_url {
            return;
        }
    }
    lines.push(format!("{}|{}", clean_url, clean_title));
    if lines.len() > 200 {
        let drop_n = lines.len() - 200;
        lines.drain(0..drop_n);
    }
    let out = lines.join("\n") + "\n";
    let _ = fs::mkdir("/Users/orbyt");
    let _ = fs::write_file(HISTORY_PATH, out.as_bytes());
    persist::mark_dirty();
}

struct BrowserTab {
    doc: HtmlDoc,
    back_stack: Vec<String>,
    forward_stack: Vec<String>,
    scroll_y: i32,
    js: ScriptEngine,
    scripts_ran: usize,
    js_alert: Option<String>,
    load_id: u64,
}

impl BrowserTab {
    fn new(url: &str, ctx: &AppContext) -> Self {
        let mut tab = Self {
            doc: load_url(url, ctx),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            scroll_y: 0,
            js: ScriptEngine::new(orbit_engines::js_engine()),
            scripts_ran: 0,
            js_alert: None,
            load_id: 0,
        };
        tab.run_page_scripts();
        tab
    }

    fn run_page_scripts(&mut self) {
        // The engine chosen in Orbit's settings applies from the next page load.
        let want = orbit_engines::js_engine();
        if self.js.kind() != want {
            self.js = ScriptEngine::new(want);
        }
        self.js.reset();
        self.scripts_ran = 0;
        self.js_alert = None;
        // Taken, not cloned: app bundles can be megabytes.
        let scripts = core::mem::take(&mut self.doc.scripts);
        let info = core::mem::take(&mut self.doc.script_info);
        let tag = format!("[{}]", self.js.name());
        // page-load scripts get a smaller budget so heavy sites cannot freeze the UI
        self.js.set_step_limit(600_000);
        for (i, s) in scripts.iter().enumerate() {
            if s.trim().is_empty() {
                continue;
            }
            self.scripts_ran += 1;
            let (module, url) = info.get(i).map(|(m, u)| (*m, u.as_str())).unwrap_or((false, ""));
            if let Err(e) = self.js.eval_page_script(s, module, url, &mut self.doc) {
                self.js.push_console(format!("{} {}", tag, e));
            }
            if let Some(a) = self.js.take_alert() {
                self.js_alert = Some(a);
            }
        }
        self.js.fire_ready_events(&mut self.doc);
        self.js.set_step_limit(1_500_000);
        if let Some(a) = self.js.take_alert() {
            self.js_alert = Some(a);
        }
    }
}

struct PendingPageLoad {
    tab: usize,
    id: u64,
    result: Arc<SpinLock<Option<HtmlDoc>>>,
}

struct PendingImageLoad {
    tab: usize,
    page_id: u64,
    url: String,
    result: Arc<SpinLock<Option<Option<crate::web::Img>>>>,
}

struct KsSavePrompt {
    host: String,
    url: String,
    username: String,
    password: String,
    os_pass: String,
    err: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KsBrowserHit {
    BannerInput,
    BannerSave,
    BannerDismiss,
    PopoverInput,
    PopoverUnlock,
    PopoverFill(u64),
    PopoverSaveCurrent,
    PopoverOpenApp,
}

pub struct BrowserApp {
    tabs: Vec<BrowserTab>,
    active_tab: usize,
    url_input: String,
    url_cursor: usize,
    url_focused: bool,
    url_select_all: bool,
    /// Ctrl+A selection of the focused page field / JS console input.
    field_sel_all: bool,
    last_vp: Cell<Rect>,
    /// Viewport x/y and page y of the last press (for MouseEvent coordinates).
    last_click: (f32, f32, f32),
    max_scroll: Cell<i32>,
    /// Navigation requested by script outside an input event (timers).
    timer_nav: Option<String>,
    js_console_open: bool,
    js_console_focused: bool,
    js_input: String,
    show_bookmarks: bool,
    bookmarks: Vec<(String, String)>,
    copy_toast_ms: u64,
    find_open: bool,
    find_query: String,
    find_match_idx: usize,
    find_match_count: usize,
    /// Engine picker (first launch, `orbyt://motores`, right-click › Motores de Orbit).
    engine_picker: Option<EnginePicker>,
    next_load_id: u64,
    pending_pages: Vec<PendingPageLoad>,
    pending_images: Vec<PendingImageLoad>,
    trust_notice_open: bool,
    ks_save_prompt: Option<KsSavePrompt>,
    ks_save_focused: bool,
    ks_popover_open: bool,
    ks_unlock_input: String,
    ks_unlock_err: &'static str,
    ks_unlock_focused: bool,
    ks_hits: RefCell<Vec<(Rect, KsBrowserHit)>>,
}

/// A page to open in Chromium ("": just open it), for the window manager.
pub static OPEN_IN_CHROMIUM: orbyt_kernel::memory::SpinLock<Option<String>> = orbyt_kernel::memory::SpinLock::new(None);

impl BrowserApp {
    pub fn ctx_open_in_chromium(&self) {
        *OPEN_IN_CHROMIUM.lock() = Some(self.tabs[self.active_tab].doc.url.clone());
    }

    pub fn new(initial_url: Option<&str>, ctx: &AppContext) -> Self {
        let start = initial_url.unwrap_or("orbyt://home");
        let mut tab = BrowserTab::new("orbyt://home", ctx);
        let redir = tab.doc.pending_nav.take();
        if let Some(next_u) = redir {
            tab.doc = load_url(&next_u, ctx);
            tab.run_page_scripts();
        }
        let url_str = tab.doc.url.clone();
        let url_len = url_str.chars().count();
        let mut app = Self {
            tabs: vec![tab],
            active_tab: 0,
            url_input: url_str,
            url_cursor: url_len,
            url_focused: false,
            url_select_all: false,
            field_sel_all: false,
            last_vp: Cell::new(Rect::new(0, 0, 860, 540)),
            last_click: (0.0, 0.0, 0.0),
            max_scroll: Cell::new(0),
            timer_nav: None,
            js_console_open: false,
            js_console_focused: false,
            js_input: String::new(),
            show_bookmarks: true,
            bookmarks: load_bookmarks(),
            copy_toast_ms: 0,
            find_open: false,
            find_query: String::new(),
            find_match_idx: 0,
            find_match_count: 0,
            engine_picker: if orbit_engines::chosen() { None } else { Some(EnginePicker::new(JsEngineKind::QuickJs, true)) },
            next_load_id: 1,
            pending_pages: Vec::new(),
            pending_images: Vec::new(),
            trust_notice_open: false,
            ks_save_prompt: None,
            ks_save_focused: false,
            ks_popover_open: false,
            ks_unlock_input: String::new(),
            ks_unlock_err: "",
            ks_unlock_focused: false,
            ks_hits: RefCell::new(Vec::new()),
        };
        if start != "orbyt://home" {
            app.navigate(start, ctx);
        }
        app
    }

    pub fn open_url(&mut self, raw_url: &str, ctx: &AppContext) {
        self.navigate(raw_url, ctx);
    }

    fn sync_url_bar(&mut self) {
        let u = self.tabs[self.active_tab].doc.url.clone();
        self.url_cursor = u.chars().count();
        self.url_input = u;
        self.url_focused = false;
        self.url_select_all = false;
    }

    fn follow_pending_nav(&mut self, ctx: &AppContext) {
        for _ in 0..3 {
            let post = self.tabs[self.active_tab].doc.pending_post.take();
            if let Some(p) = post {
                // A form submitted by a script (form.submit(), requestSubmit()…)
                self.tabs[self.active_tab].doc.pending_nav = None;
                let url = p.url.clone();
                self.navigate_inner_ex(&url, Some(&p), ctx);
                continue;
            }
            let next = self.tabs[self.active_tab].doc.pending_nav.take();
            let Some(url) = next else {
                break;
            };
            self.navigate_inner(&url, ctx);
        }
    }

    fn navigate_inner(&mut self, raw: &str, ctx: &AppContext) {
        self.navigate_inner_ex(raw, None, ctx);
    }

    fn navigate_inner_ex(&mut self, raw: &str, post: Option<&crate::web::FormSubmission>, ctx: &AppContext) {
        if matches!(raw.trim(), "orbyt://motores" | "orbyt://ajustes" | "orbyt://settings") {
            self.invalidate_pending_navigation(self.active_tab);
            self.open_engine_settings();
            self.sync_url_bar();
            return;
        }
        // "Open it in Chromium", from the start page and the ones that could not be loaded.
        if let Some(rest) = raw.trim().strip_prefix("orbyt://chromium") {
            *OPEN_IN_CHROMIUM.lock() = Some(String::from(rest.trim_start_matches('?')));
            self.invalidate_pending_navigation(self.active_tab);
            self.sync_url_bar();
            return;
        }
        let cur_url = self.tabs[self.active_tab].doc.url.clone();
        let url = crate::apps::browser_engine::normalize_url(raw);
        if crate::apps::browser_engine::requires_background_load(&url) {
            self.start_page_load(url, post.cloned(), cur_url, true, ctx);
            return;
        }
        self.invalidate_pending_navigation(self.active_tab);
        let next_doc = crate::apps::browser_engine::load_url_ex(&url, ctx, post, Some(&cur_url));
        let tab = &mut self.tabs[self.active_tab];
        if next_doc.url != cur_url {
            tab.back_stack.push(cur_url);
            tab.forward_stack.clear();
        }
        tab.doc = next_doc;
        tab.scroll_y = 0;
        tab.run_page_scripts();
        record_history(&tab.doc.url, &tab.doc.title);
        self.find_match_idx = 0;
        self.sync_url_bar();
        if self.find_open && !self.find_query.is_empty() {
            self.refresh_find(false);
        }
    }

    fn navigate(&mut self, raw: &str, ctx: &AppContext) {
        self.navigate_inner(raw, ctx);
        self.follow_pending_nav(ctx);
    }

    fn start_page_load(
        &mut self,
        url: String,
        post: Option<crate::web::FormSubmission>,
        referer: String,
        add_history: bool,
        ctx: &AppContext,
    ) {
        let tab_index = self.active_tab;
        let id = self.next_load_id;
        self.next_load_id = self.next_load_id.wrapping_add(1).max(1);
        let tab = &mut self.tabs[tab_index];
        if add_history && tab.doc.url != url {
            tab.back_stack.push(tab.doc.url.clone());
            tab.forward_stack.clear();
        }
        tab.load_id = id;
        tab.scroll_y = 0;
        self.url_input = url.clone();
        self.url_cursor = url.chars().count();
        self.url_focused = false;
        self.url_select_all = false;
        self.find_match_idx = 0;

        let result = Arc::new(SpinLock::new(None));
        let worker_result = result.clone();
        let worker_ctx = *ctx;
        if thread::spawn("orbit-carga-web", move || {
            let page = crate::apps::browser_engine::load_url_ex(&url, &worker_ctx, post.as_ref(), Some(&referer));
            *worker_result.lock() = Some(page);
        }).is_ok() {
            self.pending_pages.push(PendingPageLoad { tab: tab_index, id, result });
        } else {
            self.tabs[tab_index].load_id = 0;
            self.sync_url_bar();
        }
    }

    fn invalidate_pending_navigation(&mut self, tab_index: usize) {
        let id = self.next_load_id;
        self.next_load_id = self.next_load_id.wrapping_add(1).max(1);
        if let Some(tab) = self.tabs.get_mut(tab_index) {
            tab.load_id = id;
        }
    }

    fn go_back(&mut self, ctx: &AppContext) {
        if let Some(prev) = self.tabs[self.active_tab].back_stack.pop() {
            let tab_index = self.active_tab;
            let cur = self.tabs[tab_index].doc.url.clone();
            self.tabs[tab_index].forward_stack.push(cur.clone());
            let normalized = crate::apps::browser_engine::normalize_url(&prev);
            if crate::apps::browser_engine::requires_background_load(&normalized) {
                self.start_page_load(normalized, None, cur, false, ctx);
            } else {
                self.invalidate_pending_navigation(tab_index);
                let tab = &mut self.tabs[tab_index];
                tab.doc = load_url(&prev, ctx);
                tab.scroll_y = 0;
                tab.run_page_scripts();
                record_history(&tab.doc.url, &tab.doc.title);
                self.sync_url_bar();
                self.follow_pending_nav(ctx);
            }
        }
    }

    fn go_forward(&mut self, ctx: &AppContext) {
        if let Some(next) = self.tabs[self.active_tab].forward_stack.pop() {
            let tab_index = self.active_tab;
            let cur = self.tabs[tab_index].doc.url.clone();
            self.tabs[tab_index].back_stack.push(cur.clone());
            let normalized = crate::apps::browser_engine::normalize_url(&next);
            if crate::apps::browser_engine::requires_background_load(&normalized) {
                self.start_page_load(normalized, None, cur, false, ctx);
            } else {
                self.invalidate_pending_navigation(tab_index);
                let tab = &mut self.tabs[tab_index];
                tab.doc = load_url(&next, ctx);
                tab.scroll_y = 0;
                tab.run_page_scripts();
                record_history(&tab.doc.url, &tab.doc.title);
                self.sync_url_bar();
                self.follow_pending_nav(ctx);
            }
        }
    }

    fn reload(&mut self, ctx: &AppContext) {
        let tab_index = self.active_tab;
        let cur = self.tabs[tab_index].doc.url.clone();
        let normalized = crate::apps::browser_engine::normalize_url(&cur);
        if crate::apps::browser_engine::requires_background_load(&normalized) {
            self.start_page_load(normalized, None, cur, false, ctx);
        } else {
            self.invalidate_pending_navigation(tab_index);
            let tab = &mut self.tabs[tab_index];
            tab.doc = load_url(&cur, ctx);
            tab.run_page_scripts();
            self.sync_url_bar();
            self.follow_pending_nav(ctx);
        }
    }

    pub fn ctx_can_back(&self) -> bool {
        !self.tabs[self.active_tab].back_stack.is_empty()
    }

    pub fn ctx_copy_url(&self) {
        crate::clipboard::set_text(&self.tabs[self.active_tab].doc.url);
    }

    pub fn ctx_paste_and_go(&mut self, ctx: &AppContext) {
        let clip = crate::clipboard::get_text();
        let trimmed = clip.trim();
        if !trimmed.is_empty() {
            self.navigate(trimmed, ctx);
        }
    }

    pub fn ctx_reload(&mut self, ctx: &AppContext) {
        self.reload(ctx);
    }

    pub fn ctx_back(&mut self, ctx: &AppContext) {
        self.go_back(ctx);
    }

    pub fn ctx_toggle_js(&mut self) {
        self.js_console_open = !self.js_console_open;
        if self.js_console_open {
            self.js_console_focused = true;
        }
    }

    /// True when some text is selected (URL bar or a field selected with Ctrl+A).
    pub fn has_selection(&self) -> bool {
        if self.url_focused {
            return self.url_select_all && !self.url_input.is_empty();
        }
        self.field_sel_all
    }

    /// Copies only selected text: the URL bar when it is selected, or a field after Ctrl+A.
    pub fn copy_to_clipboard(&mut self) {
        if !self.has_selection() {
            return;
        }
        if self.url_focused {
            crate::clipboard::set_text(&self.url_input);
        } else if self.js_console_open && self.js_console_focused {
            crate::clipboard::set_text(&self.js_input);
        } else {
            let tab = &self.tabs[self.active_tab];
            if let Some(n) = tab.doc.focused {
                if tab.doc.is_text_input(n) {
                    crate::clipboard::set_text(&tab.doc.value_of(n));
                }
            }
        }
    }

    pub fn cut_to_clipboard(&mut self) {
        if !self.has_selection() {
            return;
        }
        self.copy_to_clipboard();
        self.field_sel_all = false;
        if self.url_focused {
            self.url_input.clear();
            self.url_cursor = 0;
            self.url_select_all = false;
        } else if self.js_console_open && self.js_console_focused {
            self.js_input.clear();
        } else {
            let doc = &mut self.tabs[self.active_tab].doc;
            if let Some(n) = doc.focused {
                if doc.is_text_input(n) {
                    doc.set_value(n, String::new());
                }
            }
        }
    }

    pub fn paste_from_clipboard(&mut self) {
        let clip = crate::clipboard::get_text();
        if clip.is_empty() {
            return;
        }
        let clean: String = clip.chars().filter(|&c| !c.is_control()).collect();
        if self.field_sel_all && !self.url_focused {
            // replace the selected field content
            self.field_sel_all = false;
            if self.js_console_open && self.js_console_focused {
                self.js_input.clear();
            } else {
                let doc = &mut self.tabs[self.active_tab].doc;
                if let Some(n) = doc.focused {
                    if doc.is_text_input(n) {
                        doc.set_value(n, String::new());
                    }
                }
            }
        }
        if self.url_focused {
            if self.url_select_all {
                self.url_input.clear();
                self.url_cursor = 0;
                self.url_select_all = false;
            }
            let idx = char_byte_idx(&self.url_input, self.url_cursor);
            self.url_input.insert_str(idx, &clean);
            self.url_cursor += clean.chars().count();
        } else if self.js_console_open && self.js_console_focused {
            for ch in clean.chars() {
                if self.js_input.len() < 160 {
                    self.js_input.push(ch);
                }
            }
        } else {
            let doc = &mut self.tabs[self.active_tab].doc;
            if let Some(n) = doc.focused {
                if doc.is_text_input(n) {
                    let mut v = doc.value_of(n);
                    let src = if doc.dom.tag(n) == "textarea" { clip.as_str() } else { clean.as_str() };
                    for ch in src.chars() {
                        if v.len() < 2000 && ch != '\r' {
                            v.push(ch);
                        }
                    }
                    doc.set_value(n, v);
                }
            }
        }
    }

    fn exec_js_in_tab(&mut self, code: &str, echo: bool, ctx: &AppContext) {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return;
        }
        {
            let tab = &mut self.tabs[self.active_tab];
            if echo {
                tab.js.push_console(format!("> {}", trimmed));
            }
            match tab.js.eval_with_dom(trimmed, &mut tab.doc) {
                Ok(val) => {
                    if let Some(a) = tab.js.take_alert() {
                        tab.js_alert = Some(a);
                    }
                    if echo {
                        tab.js.push_console(format!("<= {}", val.to_js_string()));
                    }
                }
                Err(e) => {
                    tab.js.push_console(format!("[Error] {}", e));
                }
            }
        }
        self.follow_pending_nav(ctx);
    }

    fn add_tab(&mut self, url: &str, ctx: &AppContext) {
        if self.tabs.len() >= 5 {
            self.navigate(url, ctx);
            return;
        }
        self.tabs.push(BrowserTab::new("orbyt://home", ctx));
        self.active_tab = self.tabs.len() - 1;
        self.sync_url_bar();
        self.navigate(url, ctx);
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return;
        }
        self.tabs.remove(idx);
        self.pending_pages.retain_mut(|p| {
            if p.tab == idx { false } else { if p.tab > idx { p.tab -= 1; } true }
        });
        self.pending_images.retain_mut(|p| {
            if p.tab == idx { false } else { if p.tab > idx { p.tab -= 1; } true }
        });
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.sync_url_bar();
    }

    fn chrome_h(&self) -> i32 {
        TOOLBAR_H + if self.show_bookmarks { BOOKMARKS_H } else { 0 } + TAB_BAR_H
    }

    fn btn_sidebar_rect(rect: Rect) -> Rect {
        Rect::new(rect.x + 78, rect.y + 10, 30, 28)
    }

    fn btn_back_rect(rect: Rect) -> Rect {
        Rect::new(rect.x + 120, rect.y + 10, 28, 28)
    }

    fn btn_fwd_rect(rect: Rect) -> Rect {
        Rect::new(rect.x + 150, rect.y + 10, 28, 28)
    }

    fn btn_home_rect(rect: Rect) -> Rect {
        Rect::new(rect.x + 180, rect.y + 10, 28, 28)
    }

    fn btn_plus_rect(rect: Rect) -> Rect {
        Rect::new(rect.right() - 38, rect.y + 10, 28, 28)
    }

    fn btn_js_rect(rect: Rect) -> Rect {
        Rect::new(rect.right() - 70, rect.y + 10, 28, 28)
    }

    fn btn_share_rect(rect: Rect) -> Rect {
        Rect::new(rect.right() - 102, rect.y + 10, 28, 28)
    }

    fn btn_keysafe_rect(rect: Rect) -> Rect {
        Rect::new(rect.right() - 134, rect.y + 10, 28, 28)
    }

    fn addr_bar_rect(rect: Rect) -> Rect {
        let left_end = rect.x + 220;
        let right_start = rect.right() - 146;
        let avail = (right_start - left_end).max(140);
        let w = avail.min(460);
        let x = (rect.x + (rect.w - w) / 2).clamp(left_end, (right_start - w).max(left_end));
        Rect::new(x, rect.y + 10, w, 28)
    }

    fn btn_reload_rect(rect: Rect) -> Rect {
        let a = Self::addr_bar_rect(rect);
        Rect::new(a.right() - 26, a.y + 2, 24, 24)
    }

    fn btn_star_rect(rect: Rect) -> Rect {
        let a = Self::addr_bar_rect(rect);
        Rect::new(a.right() - 50, a.y + 2, 24, 24)
    }

    fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|(_, u)| u == url)
    }

    fn toggle_current_bookmark(&mut self) {
        let cur_url = self.tabs[self.active_tab].doc.url.clone();
        if let Some(pos) = self.bookmarks.iter().position(|(_, u)| u == &cur_url) {
            self.bookmarks.remove(pos);
        } else {
            let raw_t = self.tabs[self.active_tab].doc.title.trim();
            let lbl = if raw_t.is_empty() {
                display_host(&cur_url)
            } else {
                raw_t.chars().take(18).collect::<String>()
            };
            self.bookmarks.push((lbl, cur_url));
        }
        save_bookmarks(&self.bookmarks);
    }

    fn refresh_find(&mut self, scroll_to: bool) {
        let vp = self.last_vp.get();
        let hits = self.tabs[self.active_tab]
            .doc
            .find_text_positions(vp.w as f32, vp.h as f32, &self.find_query);
        self.find_match_count = hits.len();
        if hits.is_empty() {
            self.find_match_idx = 0;
        } else {
            self.find_match_idx %= hits.len();
            if scroll_to {
                let target_y = (hits[self.find_match_idx] - 48).clamp(0, (self.max_scroll.get()).max(0));
                self.tabs[self.active_tab].scroll_y = target_y;
            }
        }
    }

    pub fn is_drag_region(&self, rect: Rect, mx: i32, my: i32) -> bool {
        Self::is_drag_region_rect(rect, mx, my)
    }

    pub fn is_drag_region_rect(rect: Rect, mx: i32, my: i32) -> bool {
        if my < rect.y || my >= rect.y + TOOLBAR_H {
            return false;
        }
        ![
            Self::btn_sidebar_rect(rect),
            Self::btn_back_rect(rect),
            Self::btn_fwd_rect(rect),
            Self::btn_home_rect(rect),
            Self::addr_bar_rect(rect),
            Self::btn_keysafe_rect(rect),
            Self::btn_share_rect(rect),
            Self::btn_js_rect(rect),
            Self::btn_plus_rect(rect),
        ]
        .iter()
        .any(|r| r.contains(mx, my))
    }

    fn bookmark_rects(&self, rect: Rect, bm_y: i32) -> Vec<(Rect, String, String)> {
        let mut widths = Vec::with_capacity(self.bookmarks.len());
        let mut total_w = 0i32;
        let max_row_w = (rect.w - 24).max(80);
        for (i, (label, _)) in self.bookmarks.iter().enumerate() {
            let (lw, _) = measure_text(label, FontStyle::Ui12);
            let pw = lw + 30;
            let extra = if i == 0 { pw } else { pw + 6 };
            if total_w + extra > max_row_w && i > 0 {
                break;
            }
            widths.push(pw);
            total_w += extra;
        }
        let mut bx = rect.x + (rect.w - total_w) / 2;
        let mut out = Vec::with_capacity(widths.len());
        for (i, pw) in widths.into_iter().enumerate() {
            let (ref label, ref href) = self.bookmarks[i];
            out.push((Rect::new(bx, bm_y + 3, pw, 22), label.clone(), href.clone()));
            bx += pw + 6;
        }
        out
    }

    fn alert_banner_rect(&self, rect: Rect) -> Rect {
        Rect::new(rect.x + 12, rect.y + self.chrome_h() + 6, (rect.w - 24).max(160), 28)
    }

    fn console_rect(&self, rect: Rect) -> Rect {
        let h = JS_CONSOLE_H.min((rect.h - self.chrome_h() - 40).max(0));
        Rect::new(rect.x, rect.bottom() - h, rect.w, h)
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.render_safari(canvas, rect, theme, ctx, -1, -1);
    }

    pub fn render_safari(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        theme: &Theme,
        ctx: &AppContext,
        mx: i32,
        my: i32,
    ) {
        self.ks_hits.borrow_mut().clear();
        let dark = theme.mode == ThemeMode::Dark;
        let chrome_bg = if dark {
            Color::rgb(22, 24, 30)
        } else {
            Color::rgb(253, 253, 255)
        };
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, chrome_bg);

        // 1. Unified Safari Top Toolbar
        let (tb_top, tb_bot) = if dark {
            (Color::rgb(46, 48, 55), Color::rgb(37, 39, 46))
        } else {
            (Color::rgb(248, 249, 251), Color::rgb(236, 238, 242))
        };
        canvas.fill_rect_vgradient(rect.x, rect.y, rect.w, TOOLBAR_H, tb_top, tb_bot);
        canvas.fill_rect(
            rect.x,
            rect.y,
            rect.w,
            1,
            if dark { Color::rgba(255, 255, 255, 20) } else { Color::rgba(255, 255, 255, 210) },
        );
        canvas.fill_rect(rect.x, rect.y + TOOLBAR_H - 1, rect.w, 1, theme.divider);

        let hover_bg = if dark {
            Color::rgba(255, 255, 255, 22)
        } else {
            Color::rgba(0, 0, 0, 14)
        };
        let cur_tab = &self.tabs[self.active_tab];
        let can_back = !cur_tab.back_stack.is_empty();
        let can_fwd = !cur_tab.forward_stack.is_empty();

        // Left Safari buttons: Sidebar | Back Forward Home
        let r_side = Self::btn_sidebar_rect(rect);
        if self.show_bookmarks {
            fill_rounded_rect(canvas, r_side.x, r_side.y, r_side.w, r_side.h, 7, theme.accent.with_alpha(38));
        } else if r_side.contains(mx, my) {
            fill_rounded_rect(canvas, r_side.x, r_side.y, r_side.w, r_side.h, 7, hover_bg);
        }
        draw_icon_sidebar(
            canvas,
            r_side.x + r_side.w / 2,
            r_side.y + r_side.h / 2,
            if self.show_bookmarks { theme.accent } else { theme.text_secondary },
        );
        canvas.fill_rect(rect.x + 114, rect.y + 16, 1, 16, theme.divider);

        let r_back = Self::btn_back_rect(rect);
        if can_back && r_back.contains(mx, my) {
            fill_rounded_rect(canvas, r_back.x, r_back.y, r_back.w, r_back.h, 7, hover_bg);
        }
        draw_icon_chevron_left(
            canvas,
            r_back.x + r_back.w / 2,
            r_back.y + r_back.h / 2,
            if can_back { theme.text_primary } else { theme.text_muted.with_alpha(120) },
        );

        let r_fwd = Self::btn_fwd_rect(rect);
        if can_fwd && r_fwd.contains(mx, my) {
            fill_rounded_rect(canvas, r_fwd.x, r_fwd.y, r_fwd.w, r_fwd.h, 7, hover_bg);
        }
        draw_icon_chevron_right(
            canvas,
            r_fwd.x + r_fwd.w / 2,
            r_fwd.y + r_fwd.h / 2,
            if can_fwd { theme.text_primary } else { theme.text_muted.with_alpha(120) },
        );

        let r_home = Self::btn_home_rect(rect);
        if r_home.contains(mx, my) {
            fill_rounded_rect(canvas, r_home.x, r_home.y, r_home.w, r_home.h, 7, hover_bg);
        }
        draw_icon_home(canvas, r_home.x + r_home.w / 2, r_home.y + r_home.h / 2, theme.text_secondary);

        // Center Safari Smart Search Capsule
        let addr_r = Self::addr_bar_rect(rect);
        let pill_bg = if self.url_focused {
            if dark { Color::rgb(31, 34, 42) } else { Color::WHITE }
        } else if dark {
            Color::rgb(26, 28, 34)
        } else {
            Color::rgb(225, 227, 233)
        };
        if self.url_focused {
            stroke_rounded_rect(canvas, addr_r.x - 1, addr_r.y - 1, addr_r.w + 2, addr_r.h + 2, 9, theme.accent.with_alpha(95));
        }
        fill_rounded_rect(canvas, addr_r.x, addr_r.y, addr_r.w, addr_r.h, 8, pill_bg);
        let pill_border = if self.url_focused {
            theme.accent
        } else if dark {
            Color::rgba(255, 255, 255, 22)
        } else {
            Color::rgba(0, 0, 0, 20)
        };
        stroke_rounded_rect(canvas, addr_r.x, addr_r.y, addr_r.w, addr_r.h, 8, pill_border);

        let reload_r = Self::btn_reload_rect(rect);
        let star_r = Self::btn_star_rect(rect);
        if self.url_focused {
            draw_icon_search(canvas, addr_r.x + 15, addr_r.y + addr_r.h / 2, theme.text_muted);
            let txt_x = addr_r.x + 28;
            let max_txt_w = (star_r.x - txt_x - 4).max(30);
            if self.url_select_all && !self.url_input.is_empty() {
                let sel_w = measure_text(&self.url_input, FontStyle::Ui12).0.min(max_txt_w);
                fill_rounded_rect(canvas, txt_x - 2, addr_r.y + 5, sel_w + 4, 18, 4, theme.accent.with_alpha(78));
            }
            if self.url_input.is_empty() {
                draw_text_clipped(
                    canvas,
                    txt_x,
                    addr_r.y + 7,
                    max_txt_w,
                    "Buscar o escribir sitio web",
                    FontStyle::Ui12,
                    theme.text_muted,
                );
            } else {
                draw_text_clipped(
                    canvas,
                    txt_x,
                    addr_r.y + 7,
                    max_txt_w,
                    &self.url_input,
                    FontStyle::Ui12,
                    theme.text_primary,
                );
            }
            if !self.url_select_all && ctx.cursor_blink_on {
                let b_idx = char_byte_idx(&self.url_input, self.url_cursor);
                let cw = measure_text(&self.url_input[..b_idx], FontStyle::Ui12).0.min(max_txt_w - 2);
                canvas.fill_rect(txt_x + cw, addr_r.y + 6, 2, 16, theme.accent);
            }
        } else {
            let is_home = cur_tab.doc.url == "orbyt://home";
            let host_txt = if is_home {
                String::from("Buscar o escribir sitio web")
            } else {
                display_host(&cur_tab.doc.url)
            };
            let max_txt_w = (star_r.x - addr_r.x - 30).max(40);
            let (tw, _) = measure_text(&host_txt, FontStyle::Ui12);
            let show_w = tw.min(max_txt_w);
            let group_x = addr_r.x + ((addr_r.w - 48 - show_w - 16) / 2).max(10);
            let icon_cx = group_x + 7;
            let icon_cy = addr_r.y + addr_r.h / 2;
            if is_home {
                draw_icon_search(canvas, icon_cx, icon_cy, theme.text_muted);
            } else if cur_tab.doc.url.starts_with("https://") {
                let lock_col = if dark { Color::rgb(74, 222, 128) } else { Color::rgb(22, 163, 74) };
                draw_icon_lock(canvas, icon_cx, icon_cy, lock_col);
            } else {
                draw_icon_globe(canvas, icon_cx, icon_cy, theme.text_secondary);
            }
            draw_text_clipped(
                canvas,
                group_x + 18,
                addr_r.y + 7,
                max_txt_w,
                &host_txt,
                FontStyle::Ui12,
                if is_home { theme.text_muted } else { theme.text_primary },
            );
        }

        let bookmarked = self.is_bookmarked(&cur_tab.doc.url);
        if star_r.contains(mx, my) {
            fill_rounded_rect(canvas, star_r.x, star_r.y, star_r.w, star_r.h, 6, hover_bg);
        }
        draw_icon_star(
            canvas,
            star_r.x + star_r.w / 2,
            star_r.y + star_r.h / 2,
            bookmarked,
            if bookmarked { Color::rgb(245, 180, 18) } else { theme.text_muted },
        );

        if reload_r.contains(mx, my) {
            fill_rounded_rect(canvas, reload_r.x, reload_r.y, reload_r.w, reload_r.h, 6, hover_bg);
        }
        draw_icon_reload(
            canvas,
            reload_r.x + reload_r.w / 2,
            reload_r.y + reload_r.h / 2,
            if reload_r.contains(mx, my) { theme.text_primary } else { theme.text_secondary },
        );

        // Right Safari buttons: KeySafe, Share, JavaKit </>, New Tab (+)
        let r_ks = Self::btn_keysafe_rect(rect);
        let host_now = keysafe::extract_host(&cur_tab.doc.url);
        let ks_has_match = !host_now.is_empty()
            && keysafe::entries_for_host(&host_now).is_some_and(|v| !v.is_empty());
        if self.ks_popover_open {
            fill_rounded_rect(canvas, r_ks.x, r_ks.y, r_ks.w, r_ks.h, 7, theme.accent.with_alpha(44));
        } else if r_ks.contains(mx, my) {
            fill_rounded_rect(canvas, r_ks.x, r_ks.y, r_ks.w, r_ks.h, 7, hover_bg);
        }
        draw_icon_key(
            canvas,
            r_ks.x + r_ks.w / 2,
            r_ks.y + r_ks.h / 2,
            if self.ks_popover_open { theme.accent } else { theme.text_secondary },
        );
        if self.ks_save_prompt.is_some() {
            fill_circle_aa(canvas, r_ks.right() - 5, r_ks.y + 6, 2, Color::rgb(245, 158, 11));
        } else if ks_has_match {
            fill_circle_aa(canvas, r_ks.right() - 5, r_ks.y + 6, 2, Color::rgb(74, 222, 128));
        }

        let r_share = Self::btn_share_rect(rect);
        let toast_active = self.copy_toast_ms > 0 && timer::uptime_ms().saturating_sub(self.copy_toast_ms) < 1600;
        if toast_active {
            fill_rounded_rect(canvas, r_share.x, r_share.y, r_share.w, r_share.h, 7, theme.accent.with_alpha(40));
        } else if r_share.contains(mx, my) {
            fill_rounded_rect(canvas, r_share.x, r_share.y, r_share.w, r_share.h, 7, hover_bg);
        }
        draw_icon_share(
            canvas,
            r_share.x + r_share.w / 2,
            r_share.y + r_share.h / 2,
            if toast_active { theme.accent } else { theme.text_secondary },
        );

        let r_js = Self::btn_js_rect(rect);
        let js_active = cur_tab.scripts_ran > 0 || !cur_tab.js.logs().is_empty();
        if self.js_console_open {
            fill_rounded_rect(canvas, r_js.x, r_js.y, r_js.w, r_js.h, 7, theme.accent.with_alpha(44));
        } else if r_js.contains(mx, my) {
            fill_rounded_rect(canvas, r_js.x, r_js.y, r_js.w, r_js.h, 7, hover_bg);
        }
        draw_icon_code(
            canvas,
            r_js.x + r_js.w / 2,
            r_js.y + r_js.h / 2,
            if self.js_console_open { theme.accent } else { theme.text_secondary },
        );
        if js_active {
            fill_circle_aa(canvas, r_js.right() - 5, r_js.y + 6, 2, Color::rgb(74, 222, 128));
        }

        let r_plus = Self::btn_plus_rect(rect);
        if r_plus.contains(mx, my) {
            fill_rounded_rect(canvas, r_plus.x, r_plus.y, r_plus.w, r_plus.h, 7, hover_bg);
        }
        draw_icon_plus(canvas, r_plus.x + r_plus.w / 2, r_plus.y + r_plus.h / 2, theme.text_secondary);

        // 2. Optional Centered Favorites / Bookmarks Bar
        let mut next_y = rect.y + TOOLBAR_H;
        if self.show_bookmarks {
            let bm_y = next_y;
            let bm_bg = if dark { Color::rgb(34, 36, 43) } else { Color::rgb(235, 237, 241) };
            canvas.fill_rect(rect.x, bm_y, rect.w, BOOKMARKS_H, bm_bg);
            canvas.fill_rect(rect.x, bm_y + BOOKMARKS_H - 1, rect.w, 1, theme.divider);

            for (br, label, href) in self.bookmark_rects(rect, bm_y) {
                let active = cur_tab.doc.url == href
                    || (href.contains("youtube.com") && cur_tab.doc.url.contains("youtube.com"));
                if active {
                    crate::liquidkit::select(canvas, "browser.bookmarks", crate::liquidkit::id_of(&href), orbyt_gfx::Rect::new(br.x, br.y, br.w, br.h), 6, theme.accent.with_alpha(40));
                } else if br.contains(mx, my) {
                    fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 6, hover_bg);
                }
                draw_site_favicon(canvas, br.x + 12, br.y + 11, &href, theme);
                draw_text(
                    canvas,
                    br.x + 22,
                    br.y + 4,
                    &label,
                    FontStyle::Ui12,
                    if active { theme.accent } else { theme.text_secondary },
                );
            }
            next_y += BOOKMARKS_H;
        }

        // 3. Full-Width Safari Tab Strip
        let tab_y = next_y;
        let strip_bg = if dark { Color::rgb(27, 29, 35) } else { Color::rgb(224, 226, 232) };
        canvas.fill_rect(rect.x, tab_y, rect.w, TAB_BAR_H, strip_bg);
        canvas.fill_rect(rect.x, tab_y + TAB_BAR_H - 1, rect.w, 1, theme.divider);

        let tab_count = self.tabs.len().max(1);
        let avail_w = (rect.w - 8).max(80);
        let base_tw = avail_w / tab_count as i32;
        let rem_tw = avail_w % tab_count as i32;
        let active_tab_bg = if dark { Color::rgb(46, 49, 58) } else { Color::rgb(252, 253, 255) };

        let mut tx = rect.x + 4;
        for (i, tab) in self.tabs.iter().enumerate() {
            let tw = base_tw + if i + 1 == tab_count { rem_tw } else { 0 };
            let tr = Rect::new(tx + 2, tab_y + 3, (tw - 4).max(32), TAB_BAR_H - 6);
            let active = i == self.active_tab;
            let hovered = tr.contains(mx, my);

            if active {
                fill_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 6, active_tab_bg);
                let bcol = if dark { Color::rgba(255, 255, 255, 24) } else { Color::rgba(0, 0, 0, 22) };
                stroke_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 6, bcol);
            } else if hovered {
                fill_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 6, hover_bg);
            }

            if i > 0 && !active && i.saturating_sub(1) != self.active_tab {
                canvas.fill_rect(tx, tab_y + 7, 1, TAB_BAR_H - 14, theme.divider);
            }

            let show_close = tab_count > 1 && (active || hovered);
            let close_r = Rect::new(tr.x + 4, tr.y + 3, 16, 16);
            if show_close {
                if close_r.contains(mx, my) {
                    fill_circle_aa(canvas, close_r.x + 8, close_r.y + 8, 7, hover_bg);
                }
                draw_icon_close_x(
                    canvas,
                    close_r.x + 8,
                    close_r.y + 8,
                    if close_r.contains(mx, my) { theme.text_primary } else { theme.text_muted },
                );
            }

            let left_pad = if tab_count > 1 { 24 } else { 8 };
            let right_pad = 8;
            let max_title_w = (tr.w - left_pad - right_pad - 18).max(20);
            let (title_w, _) = measure_text(&tab.doc.title, FontStyle::Ui12);
            let shown_w = title_w.min(max_title_w);
            let content_w = 16 + shown_w;
            let start_x = tr.x + left_pad + ((tr.w - left_pad - right_pad - content_w) / 2).max(0);
            draw_site_favicon(canvas, start_x + 6, tr.y + tr.h / 2, &tab.doc.url, theme);
            draw_text_clipped(
                canvas,
                start_x + 17,
                tr.y + 4,
                max_title_w,
                &tab.doc.title,
                FontStyle::Ui12,
                if active { theme.text_primary } else { theme.text_secondary },
            );

            tx += tw;
        }

        // 4. Scrollable HTML/CSS Viewport
        let hdr_h = self.chrome_h();
        let con_h = if self.js_console_open {
            self.console_rect(rect).h
        } else {
            0
        };
        let alert_h = if cur_tab.js_alert.is_some() { 34 } else { 0 };
        let find_h = if self.find_open { 32 } else { 0 };
        let ks_bar_h = if self.ks_save_prompt.is_some() { 38 } else { 0 };
        if self.find_open {
            let fy = rect.y + hdr_h + alert_h;
            canvas.fill_rect(rect.x, fy, rect.w, 31, theme.surface_elevated);
            canvas.fill_rect(rect.x, fy + 31, rect.w, 1, theme.divider);
            draw_text(canvas, rect.x + 14, fy + 8, "Buscar:", FontStyle::Ui12, theme.text_secondary);
            let qbox = Rect::new(rect.x + 70, fy + 4, (rect.w - 230).max(90), 23);
            fill_rounded_rect(canvas, qbox.x, qbox.y, qbox.w, qbox.h, 6, theme.window_bg);
            stroke_rounded_rect(canvas, qbox.x, qbox.y, qbox.w, qbox.h, 6, theme.accent);
            draw_text_clipped(
                canvas,
                qbox.x + 8,
                qbox.y + 4,
                qbox.w - 16,
                &self.find_query,
                FontStyle::Ui12,
                theme.text_primary,
            );
            let cnt = if self.find_match_count == 0 {
                String::from("0/0")
            } else {
                format!("{}/{}", (self.find_match_idx % self.find_match_count) + 1, self.find_match_count)
            };
            draw_text(canvas, rect.right() - 148, fy + 8, &cnt, FontStyle::Ui12, theme.text_muted);

            let next_r = Rect::new(rect.right() - 96, fy + 4, 52, 23);
            fill_rounded_rect(canvas, next_r.x, next_r.y, next_r.w, next_r.h, 6, theme.window_bg);
            stroke_rounded_rect(canvas, next_r.x, next_r.y, next_r.w, next_r.h, 6, theme.divider);
            draw_text(canvas, next_r.x + 12, next_r.y + 4, "Sig.", FontStyle::Ui12, theme.text_primary);

            let x_r = Rect::new(rect.right() - 36, fy + 4, 22, 23);
            fill_rounded_rect(canvas, x_r.x, x_r.y, x_r.w, x_r.h, 6, theme.window_bg);
            draw_text(canvas, x_r.x + 7, x_r.y + 4, "x", FontStyle::Ui12, theme.text_secondary);
        }
        let vp = Rect::new(
            rect.x,
            rect.y + hdr_h + alert_h + find_h + ks_bar_h,
            rect.w,
            (rect.h - hdr_h - con_h - alert_h - find_h - ks_bar_h).max(20),
        );
        self.last_vp.set(vp);
        let doc_h = cur_tab.doc.paint(canvas, vp, cur_tab.scroll_y as f32, ctx.cursor_blink_on) as i32;
        let total_content_h = doc_h.max(1);
        let max_scr = (total_content_h - vp.h).max(0);
        self.max_scroll.set(max_scr);
        canvas.push_clip(vp);
        if max_scr > 0 && vp.h > 40 {
            let track_h = vp.h - 12;
            let thumb_h = ((vp.h * track_h) / total_content_h.max(1)).clamp(28, (track_h).max(28));
            let thumb_y = vp.y + 6 + ((cur_tab.scroll_y.min(max_scr) * (track_h - thumb_h)) / max_scr);
            fill_rounded_rect(canvas, vp.right() - 8, thumb_y, 5, thumb_h, 2, Color::rgba(0, 0, 0, 90));
        }
        canvas.pop_clip();
        if cur_tab.doc.has_pending_images() {
            let msg = "Cargando imágenes…";
            let (tw, _) = measure_text(msg, FontStyle::Ui12);
            let r = Rect::new(vp.x + 8, vp.bottom() - 26, tw + 16, 20);
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 6, Color::rgba(30, 30, 30, 200));
            draw_text(canvas, r.x + 8, r.y + 3, msg, FontStyle::Ui12, Color::WHITE);
        }

        if let Some(ref alert_msg) = cur_tab.js_alert {
            let ar = self.alert_banner_rect(rect);
            fill_rounded_rect(canvas, ar.x, ar.y, ar.w, ar.h, 7, theme.accent.with_alpha(38));
            stroke_rounded_rect(canvas, ar.x, ar.y, ar.w, ar.h, 7, theme.accent.with_alpha(180));
            draw_text_clipped(
                canvas,
                ar.x + 10,
                ar.y + 7,
                (ar.w - 78).max(40),
                &format!("{}: {}", cur_tab.js.name(), alert_msg),
                FontStyle::Ui12,
                theme.text_primary,
            );
            let close_r = Rect::new(ar.right() - 56, ar.y + 4, 50, 20);
            fill_rounded_rect(canvas, close_r.x, close_r.y, close_r.w, close_r.h, 5, theme.accent);
            draw_text(canvas, close_r.x + 15, close_r.y + 3, "OK", FontStyle::Ui12, Color::WHITE);
        }

        if self.js_console_open {
            let cr = self.console_rect(rect);
            if cr.h >= 60 {
                canvas.fill_rect(cr.x, cr.y, cr.w, cr.h, theme.sidebar_bg);
                canvas.fill_rect(cr.x, cr.y, cr.w, 1, theme.divider);

                canvas.fill_rect(cr.x, cr.y + 1, cr.w, 22, theme.window_bg);
                canvas.fill_rect(cr.x, cr.y + 23, cr.w, 1, theme.divider);
                draw_text(
                    canvas,
                    cr.x + 10,
                    cr.y + 4,
                    &format!("Consola {} ({} scripts) · motor web OrbitEngine", cur_tab.js.name(), cur_tab.scripts_ran),
                    FontStyle::Ui12,
                    theme.text_secondary,
                );
                let clr_r = Rect::new(cr.right() - 68, cr.y + 3, 58, 17);
                fill_rounded_rect(canvas, clr_r.x, clr_r.y, clr_r.w, clr_r.h, 4, theme.surface_elevated);
                draw_text(canvas, clr_r.x + 8, clr_r.y + 1, "Limpiar", FontStyle::Ui12, theme.text_secondary);

                let logs = cur_tab.js.logs();
                let mut ly = cr.y + 27;
                let max_lines = 4usize;
                let start_l = logs.len().saturating_sub(max_lines);
                for line in &logs[start_l..] {
                    let col = if line.starts_with("[Error]") || line.starts_with("[JavaKit]") || line.starts_with("[QuickJS]") || line.starts_with("Uncaught") {
                        Color::rgb(248, 113, 113)
                    } else if line.starts_with("[alert]") {
                        Color::rgb(250, 204, 21)
                    } else if line.starts_with("<=") {
                        Color::rgb(74, 222, 128)
                    } else if line.starts_with('>') {
                        theme.accent
                    } else {
                        theme.text_primary
                    };
                    draw_text_clipped(canvas, cr.x + 10, ly, cr.w - 20, line, FontStyle::Mono14, col);
                    ly += 17;
                }

                let inp_r = Rect::new(cr.x + 8, cr.bottom() - 28, (cr.w - 16).max(60), 22);
                fill_rounded_rect(canvas, inp_r.x, inp_r.y, inp_r.w, inp_r.h, 6, theme.surface_elevated);
                stroke_rounded_rect(
                    canvas,
                    inp_r.x,
                    inp_r.y,
                    inp_r.w,
                    inp_r.h,
                    6,
                    if self.js_console_focused { theme.accent } else { theme.divider },
                );
                draw_text(canvas, inp_r.x + 8, inp_r.y + 3, ">", FontStyle::Mono14, theme.accent);
                if self.js_input.is_empty() {
                    draw_text_clipped(
                        canvas,
                        inp_r.x + 22,
                        inp_r.y + 4,
                        inp_r.w - 30,
                        "Escribe JS (ej: 2 + 2, document.title = \"Hola\")...",
                        FontStyle::Ui12,
                        theme.text_muted,
                    );
                } else {
                    draw_text_clipped(
                        canvas,
                        inp_r.x + 22,
                        inp_r.y + 3,
                        inp_r.w - 30,
                        &self.js_input,
                        FontStyle::Mono14,
                        theme.text_primary,
                    );
                }
                if self.js_console_focused && ctx.cursor_blink_on {
                    let tw = measure_text(&self.js_input, FontStyle::Mono14).0.min(inp_r.w - 34);
                    canvas.fill_rect(inp_r.x + 22 + tw, inp_r.y + 4, 2, 14, theme.accent);
                }
            }
        }

        if toast_active {
            let tw = 86;
            let tx = (r_share.x + r_share.w / 2 - tw / 2).clamp(rect.x + 8, (rect.right() - tw - 8).max(rect.x + 8));
            let ty = rect.y + TOOLBAR_H + 4;
            fill_rounded_rect(
                canvas,
                tx,
                ty,
                tw,
                22,
                6,
                if dark { Color::rgba(28, 32, 42, 236) } else { Color::rgba(24, 26, 32, 232) },
            );
            stroke_rounded_rect(canvas, tx, ty, tw, 22, 6, theme.accent.with_alpha(150));
            draw_text(canvas, tx + 9, ty + 4, "URL copiada", FontStyle::Ui12, Color::WHITE);
        }

        if let Some(ref prompt) = self.ks_save_prompt {
            self.render_ks_save_banner(canvas, rect, hdr_h + alert_h + find_h, prompt, theme, ctx);
        }

        if let Some(ref p) = self.engine_picker {
            p.render(canvas, rect, theme, mx, my);
        }

        if self.ks_popover_open {
            self.render_ks_popover(canvas, rect, theme, ctx, mx, my);
        }
    }

    /// Opens Orbit's engine settings (JavaScript: QuickJS / JavaKit; browser: OrbitEngine).
    pub fn open_engine_settings(&mut self) {
        self.engine_picker = Some(EnginePicker::new(orbit_engines::js_engine(), false));
        self.url_focused = false;
        self.js_console_focused = false;
    }

    fn finish_engine_picker(&mut self, act: PickerAction, ctx: &AppContext) {
        match act {
            PickerAction::None => {}
            PickerAction::Cancel => self.engine_picker = None,
            PickerAction::Done(kind) => {
                let first = self.engine_picker.as_ref().map(|p| p.first_run).unwrap_or(false);
                self.engine_picker = None;
                let changed = self.tabs[self.active_tab].js.kind() != kind;
                orbit_engines::set_js_engine(kind);
                orbyt_kernel::serial_println!("[ORBIT] motor JavaScript: {} (motor web: OrbitEngine)", kind.name());
                if changed || first {
                    self.reload(ctx);
                }
            }
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32, ctx: &AppContext) -> AppAction {
        if let Some(p) = self.engine_picker.as_mut() {
            let act = p.on_mouse_down(rect, mx, my);
            self.finish_engine_picker(act, ctx);
            return AppAction::None;
        }
        if self.ks_popover_open || self.ks_save_prompt.is_some() {
            let hits = self.ks_hits.borrow().clone();
            for (r, hit) in hits.into_iter().rev() {
                if r.contains(mx, my) {
                    return self.handle_ks_hit(hit, ctx);
                }
            }
            if self.ks_popover_open && !Self::btn_keysafe_rect(rect).contains(mx, my) {
                self.ks_popover_open = false;
                self.ks_unlock_focused = false;
            }
            self.ks_save_focused = false;
        }
        // 1. Unified Toolbar interactions
        if my >= rect.y && my < rect.y + TOOLBAR_H {
            self.js_console_focused = false;
            if Self::btn_sidebar_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.show_bookmarks = !self.show_bookmarks;
                return AppAction::None;
            }
            if Self::btn_back_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.go_back(ctx);
                return AppAction::None;
            }
            if Self::btn_fwd_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.go_forward(ctx);
                return AppAction::None;
            }
            if Self::btn_home_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.navigate("orbyt://home", ctx);
                return AppAction::None;
            }
            if Self::btn_reload_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.reload(ctx);
                return AppAction::None;
            }
            if Self::btn_star_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.toggle_current_bookmark();
                return AppAction::None;
            }
            if Self::addr_bar_rect(rect).contains(mx, my) {
                self.url_focused = true;
                self.url_select_all = true;
                self.url_cursor = self.url_input.chars().count();
                return AppAction::None;
            }
            if Self::btn_share_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.ctx_copy_url();
                self.copy_toast_ms = timer::uptime_ms().max(1);
                return AppAction::None;
            }
            if Self::btn_keysafe_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.url_select_all = false;
                self.js_console_focused = false;
                self.ks_popover_open = !self.ks_popover_open;
                self.ks_unlock_err = "";
                self.ks_unlock_focused = self.ks_popover_open && prefs::has_password() && !keysafe::is_unlocked();
                return AppAction::None;
            }
            if Self::btn_js_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.url_select_all = false;
                self.js_console_open = !self.js_console_open;
                self.js_console_focused = self.js_console_open;
                return AppAction::None;
            }
            if Self::btn_plus_rect(rect).contains(mx, my) {
                self.url_focused = false;
                self.add_tab("orbyt://home", ctx);
                return AppAction::None;
            }
            self.url_focused = false;
            self.url_select_all = false;
            return AppAction::None;
        }

        // 2. Bookmarks bar interactions (when visible)
        let mut next_y = rect.y + TOOLBAR_H;
        if self.show_bookmarks {
            let bm_y = next_y;
            if my >= bm_y && my < bm_y + BOOKMARKS_H {
                self.url_focused = false;
                self.js_console_focused = false;
                for (br, _, href) in self.bookmark_rects(rect, bm_y) {
                    if br.contains(mx, my) {
                        self.navigate(&href, ctx);
                        return AppAction::None;
                    }
                }
                return AppAction::None;
            }
            next_y += BOOKMARKS_H;
        }

        // 3. Full-width Tab Bar interactions
        let tab_y = next_y;
        if my >= tab_y && my < tab_y + TAB_BAR_H {
            self.url_focused = false;
            self.js_console_focused = false;
            let tab_count = self.tabs.len().max(1);
            let avail_w = (rect.w - 8).max(80);
            let base_tw = avail_w / tab_count as i32;
            let rem_tw = avail_w % tab_count as i32;
            let mut tx = rect.x + 4;
            for i in 0..tab_count {
                let tw = base_tw + if i + 1 == tab_count { rem_tw } else { 0 };
                let tr = Rect::new(tx + 2, tab_y + 3, (tw - 4).max(32), TAB_BAR_H - 6);
                if mx >= tx && mx < tx + tw {
                    let close_r = Rect::new(tr.x + 4, tr.y + 3, 16, 16);
                    if tab_count > 1 && close_r.contains(mx, my) {
                        self.close_tab(i);
                    } else {
                        self.active_tab = i;
                        self.sync_url_bar();
                    }
                    return AppAction::None;
                }
                tx += tw;
            }
            return AppAction::None;
        }

        if self.js_console_open {
            let cr = self.console_rect(rect);
            if cr.contains(mx, my) {
                self.url_focused = false;
                let clr_r = Rect::new(cr.right() - 68, cr.y + 3, 58, 17);
                if clr_r.contains(mx, my) {
                    self.tabs[self.active_tab].js.clear_logs();
                } else {
                    self.js_console_focused = true;
                }
                return AppAction::None;
            }
        }

        self.url_focused = false;
        self.js_console_focused = false;

        if self.tabs[self.active_tab].js_alert.is_some() {
            let ar = self.alert_banner_rect(rect);
            if ar.contains(mx, my) {
                self.tabs[self.active_tab].js_alert = None;
                return AppAction::None;
            }
        }

        if self.find_open {
            let alert_h = if self.tabs[self.active_tab].js_alert.is_some() { 34 } else { 0 };
            let fy = rect.y + self.chrome_h() + alert_h;
            if my >= fy && my < fy + 32 {
                let next_r = Rect::new(rect.right() - 96, fy + 4, 52, 23);
                let x_r = Rect::new(rect.right() - 36, fy + 4, 22, 23);
                if x_r.contains(mx, my) {
                    self.find_open = false;
                } else if next_r.contains(mx, my) {
                    self.find_match_idx = self.find_match_idx.wrapping_add(1);
                    self.refresh_find(true);
                }
                return AppAction::None;
            }
        }

        let vp = self.last_vp.get();
        if vp.contains(mx, my) {
            let px = (mx - vp.x) as f32;
            let py = (my - vp.y) as f32;
            let scroll_y = self.tabs[self.active_tab].scroll_y as f32;
            let hit = {
                let tab = &self.tabs[self.active_tab];
                tab.doc.hit(vp.w as f32, vp.h as f32, px, py, scroll_y)
            };
            self.tabs[self.active_tab].doc.set_active(hit);
            self.last_click = (px, py, py + scroll_y);
            if let Some(n) = hit {
                let vid_node = self.tabs[self.active_tab]
                    .doc
                    .ancestors(n)
                    .into_iter()
                    .find(|&a| self.tabs[self.active_tab].doc.dom.tag(a) == "video");
                if let Some(vn) = vid_node {
                    let b = self.tabs[self.active_tab].doc.video_box(vp.w as f32, vp.h as f32, vn);
                    if let Some((bx, by, bw, bh)) = b {
                        let rel_x = px - bx;
                        let rel_y = (py + scroll_y) - by;
                        self.tabs[self.active_tab].doc.click_video(vn, rel_x, rel_y, bw, bh);
                        return AppAction::None;
                    }
                }
            }
            self.click_node(hit, ctx);
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &AppContext) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some(p) = self.engine_picker.as_mut() {
            let act = p.on_key(key);
            self.finish_engine_picker(act, ctx);
            return AppAction::None;
        }
        if !(key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Char('a') | KeyCode::Char('A'))) {
            self.field_sel_all = false;
        }

        if key.ctrl {
            match key.code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    if self.url_focused {
                        self.url_select_all = true;
                        self.url_cursor = self.url_input.chars().count();
                    } else {
                        let tab = &self.tabs[self.active_tab];
                        let field = (self.js_console_open && self.js_console_focused)
                            || tab.doc.focused.map(|n| tab.doc.is_text_input(n)).unwrap_or(false);
                        self.field_sel_all = field;
                    }
                    return AppAction::None;
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.url_focused = true;
                    self.js_console_focused = false;
                    self.tabs[self.active_tab].doc.set_focus(None);
                    self.url_select_all = true;
                    self.url_cursor = self.url_input.chars().count();
                    return AppAction::None;
                }
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    self.add_tab("orbyt://home", ctx);
                    return AppAction::None;
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    self.reload(ctx);
                    return AppAction::None;
                }
                KeyCode::Char('f') | KeyCode::Char('F') => {
                    self.find_open = !self.find_open;
                    self.url_focused = false;
                    self.js_console_focused = false;
                    self.tabs[self.active_tab].doc.set_focus(None);
                    if self.find_open && !self.find_query.is_empty() {
                        self.refresh_find(true);
                    }
                    return AppAction::None;
                }
                KeyCode::Char('h') | KeyCode::Char('H') => {
                    self.url_focused = false;
                    self.js_console_focused = false;
                    self.navigate("orbyt://history", ctx);
                    return AppAction::None;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    self.copy_to_clipboard();
                    return AppAction::None;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    self.cut_to_clipboard();
                    return AppAction::None;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    self.paste_from_clipboard();
                    return AppAction::None;
                }
                _ => {}
            }
        }

        if key.alt {
            match key.code {
                KeyCode::Left => {
                    self.go_back(ctx);
                    return AppAction::None;
                }
                KeyCode::Right => {
                    self.go_forward(ctx);
                    return AppAction::None;
                }
                _ => {}
            }
        }

        if self.ks_popover_open && self.ks_unlock_focused {
            match key.code {
                KeyCode::Escape => {
                    self.ks_popover_open = false;
                    self.ks_unlock_focused = false;
                }
                KeyCode::Backspace => {
                    self.ks_unlock_input.pop();
                    self.ks_unlock_err = "";
                }
                KeyCode::Enter => {
                    let _ = self.handle_ks_hit(KsBrowserHit::PopoverUnlock, ctx);
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.ks_unlock_input.len() < 64 => {
                    self.ks_unlock_input.push(c);
                    self.ks_unlock_err = "";
                }
                _ => {}
            }
            return AppAction::None;
        }

        if self.ks_save_prompt.is_some() && self.ks_save_focused {
            match key.code {
                KeyCode::Escape => {
                    self.ks_save_focused = false;
                }
                KeyCode::Backspace => {
                    if let Some(p) = self.ks_save_prompt.as_mut() {
                        p.os_pass.pop();
                        p.err = None;
                    }
                }
                KeyCode::Enter => {
                    let _ = self.handle_ks_hit(KsBrowserHit::BannerSave, ctx);
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                    if let Some(p) = self.ks_save_prompt.as_mut() {
                        if p.os_pass.len() < 64 {
                            p.os_pass.push(c);
                            p.err = None;
                        }
                    }
                }
                _ => {}
            }
            return AppAction::None;
        }

        if self.url_focused {
            match key.code {
                KeyCode::Escape => self.sync_url_bar(),
                KeyCode::Enter => {
                    let target = self.url_input.clone();
                    self.navigate(&target, ctx);
                }
                KeyCode::Backspace => {
                    if self.url_select_all {
                        self.url_input.clear();
                        self.url_cursor = 0;
                        self.url_select_all = false;
                    } else if self.url_cursor > 0 {
                        let end_b = char_byte_idx(&self.url_input, self.url_cursor);
                        let start_b = char_byte_idx(&self.url_input, self.url_cursor - 1);
                        self.url_input.drain(start_b..end_b);
                        self.url_cursor -= 1;
                    }
                }
                KeyCode::Delete => {
                    if self.url_select_all {
                        self.url_input.clear();
                        self.url_cursor = 0;
                        self.url_select_all = false;
                    } else {
                        let len = self.url_input.chars().count();
                        if self.url_cursor < len {
                            let start_b = char_byte_idx(&self.url_input, self.url_cursor);
                            let end_b = char_byte_idx(&self.url_input, self.url_cursor + 1);
                            self.url_input.drain(start_b..end_b);
                        }
                    }
                }
                KeyCode::Left => {
                    self.url_select_all = false;
                    if self.url_cursor > 0 {
                        self.url_cursor -= 1;
                    }
                }
                KeyCode::Right => {
                    self.url_select_all = false;
                    if self.url_cursor < self.url_input.chars().count() {
                        self.url_cursor += 1;
                    }
                }
                KeyCode::Home => {
                    self.url_select_all = false;
                    self.url_cursor = 0;
                }
                KeyCode::End => {
                    self.url_select_all = false;
                    self.url_cursor = self.url_input.chars().count();
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt => {
                    if self.url_select_all {
                        self.url_input.clear();
                        self.url_cursor = 0;
                        self.url_select_all = false;
                    }
                    let idx = char_byte_idx(&self.url_input, self.url_cursor);
                    self.url_input.insert(idx, c);
                    self.url_cursor += 1;
                }
                _ => {}
            }
            return AppAction::None;
        }

        if self.find_open && !self.js_console_focused {
            match key.code {
                KeyCode::Escape => {
                    self.find_open = false;
                    return AppAction::None;
                }
                KeyCode::Backspace => {
                    self.find_query.pop();
                    self.find_match_idx = 0;
                    self.refresh_find(true);
                    return AppAction::None;
                }
                KeyCode::Enter => {
                    self.find_match_idx = self.find_match_idx.wrapping_add(1);
                    self.refresh_find(true);
                    return AppAction::None;
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                    if self.find_query.len() < 48 {
                        self.find_query.push(c);
                        self.find_match_idx = 0;
                        self.refresh_find(true);
                    }
                    return AppAction::None;
                }
                _ => {}
            }
        }

        if self.js_console_open && self.js_console_focused {
            match key.code {
                KeyCode::Escape => {
                    self.js_console_focused = false;
                }
                KeyCode::Backspace => {
                    self.js_input.pop();
                }
                KeyCode::Enter => {
                    let expr = core::mem::take(&mut self.js_input);
                    self.exec_js_in_tab(&expr, true, ctx);
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.js_input.len() < 160 => {
                    self.js_input.push(c);
                }
                _ => {}
            }
            return AppAction::None;
        }

        // JS keyboard events: keydown/keyup on the focused element (or body), bubbling to document/window
        if let Some(u) = self.timer_nav.take() {
            self.tabs[self.active_tab].doc.pending_nav = Some(u);
            self.follow_pending_nav(ctx);
        }
        {
            let tab = &mut self.tabs[self.active_tab];
            let target = tab.doc.focused.unwrap_or(tab.doc.dom.body);
            let ids: Vec<String> = tab.doc.ancestors(target).iter().map(|a| format!("__o{}", a)).collect();
            let (k, code, kc) = js_key_names(key.code, key.shift);
            let extra = [
                ("key", JsVal::Str(k)),
                ("code", JsVal::Str(code)),
                ("keyCode", JsVal::Num(kc)),
                ("which", JsVal::Num(kc)),
                ("ctrlKey", JsVal::Bool(key.ctrl)),
                ("altKey", JsVal::Bool(key.alt)),
                ("shiftKey", JsVal::Bool(key.shift)),
            ];
            let prevented = tab.js.dispatch_event(&ids, "keydown", &extra, &mut tab.doc);
            tab.js.dispatch_event(&ids, "keyup", &extra, &mut tab.doc);
            if let Some(a) = tab.js.take_alert() {
                tab.js_alert = Some(a);
            }
            if tab.doc.pending_nav.is_some() {
                self.follow_pending_nav(ctx);
                return AppAction::None;
            }
            if prevented {
                return AppAction::None;
            }
        }

        if let Some(n) = self.tabs[self.active_tab].doc.focused {
            if self.tabs[self.active_tab].doc.is_text_input(n) {
                let mut submit = false;
                {
                    let doc = &mut self.tabs[self.active_tab].doc;
                    let mut v = doc.value_of(n);
                    let is_area = doc.dom.tag(n) == "textarea";
                    match key.code {
                        KeyCode::Escape => {
                            doc.set_focus(None);
                            return AppAction::None;
                        }
                        KeyCode::Backspace => {
                            v.pop();
                        }
                        KeyCode::Enter => {
                            if is_area {
                                v.push('\n');
                            } else {
                                submit = true;
                            }
                        }
                        KeyCode::Tab => {
                            // move focus to the next text field
                            let fields = doc.dom.find_all(doc.dom.html, &|d: &crate::web::dom::Dom, x| matches!(d.tag(x), "input" | "textarea"));
                            let pos = fields.iter().position(|&f| f == n).unwrap_or(0);
                            let next = fields.iter().skip(pos + 1).copied().find(|&f| doc.is_text_input(f));
                            doc.set_focus(next);
                            return AppAction::None;
                        }
                        KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && v.len() < 2000 => {
                            v.push(c);
                        }
                        _ => return AppAction::None,
                    }
                    doc.set_value(n, v);
                }
                {
                    let tab = &mut self.tabs[self.active_tab];
                    let ids: Vec<String> = tab.doc.ancestors(n).iter().map(|a| format!("__o{}", a)).collect();
                    tab.js.dispatch_event(&ids, if submit { "change" } else { "input" }, &[], &mut tab.doc);
                    if let Some(a) = tab.js.take_alert() {
                        tab.js_alert = Some(a);
                    }
                }
                if submit {
                    self.maybe_prompt_save_password(Some(n));
                    self.submit_form_of(n, ctx);
                }
                return AppAction::None;
            }
        }

        let max_s = self.max_scroll.get();
        let tab = &mut self.tabs[self.active_tab];
        match key.code {
            KeyCode::Down => tab.scroll_y = (tab.scroll_y + 40).min(max_s),
            KeyCode::Up => tab.scroll_y = (tab.scroll_y - 40).max(0),
            KeyCode::PageDown | KeyCode::Char(' ') => tab.scroll_y = (tab.scroll_y + 400).min(max_s),
            KeyCode::PageUp => tab.scroll_y = (tab.scroll_y - 400).max(0),
            KeyCode::Home => tab.scroll_y = 0,
            KeyCode::End => tab.scroll_y = max_s,
            _ => {}
        }

        AppAction::None
    }

    /// Loads pending images of the visible tab progressively. Returns true when it repainted.
    pub fn is_loading(&self) -> bool {
        let tab = &self.tabs[self.active_tab];
        let doc = &tab.doc;
        doc.has_pending_images()
            || doc.has_playing_video()
            || tab.js.has_timers()
            || !doc.pending_scripts.is_empty()
            || self.pending_pages.iter().any(|p| p.tab == self.active_tab && p.id == tab.load_id)
            || self.pending_images.iter().any(|p| p.tab == self.active_tab && p.page_id == tab.load_id)
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.pending_pages.len() {
            let page = self.pending_pages[i].result.lock().take();
            if let Some(page) = page {
                let pending = self.pending_pages.remove(i);
                if let Some(tab) = self.tabs.get_mut(pending.tab) {
                    if tab.load_id == pending.id {
                        tab.doc = page;
                        tab.run_page_scripts();
                        record_history(&tab.doc.url, &tab.doc.title);
                        if pending.tab == self.active_tab {
                            self.sync_url_bar();
                        }
                        changed = true;
                    }
                }
            } else {
                i += 1;
            }
        }

        let mut i = 0;
        while i < self.pending_images.len() {
            let image = self.pending_images[i].result.lock().take();
            if let Some(image) = image {
                let pending = self.pending_images.remove(i);
                if let Some(tab) = self.tabs.get_mut(pending.tab) {
                    if tab.load_id == pending.page_id {
                        changed |= tab.doc.finish_image_request(pending.url, image);
                    }
                }
            } else {
                i += 1;
            }
        }

        // Keep image downloads off the UI thread too. A few workers provide progressive loading
        // without letting a large page create an unbounded number of kernel threads.
        while self.pending_images.len() < crate::apps::browser_engine::IMAGE_WORKERS {
            let tab_index = self.active_tab;
            let Some(url) = self.tabs[tab_index].doc.take_image_request() else { break };
            let page_id = self.tabs[tab_index].load_id;
            let result = Arc::new(SpinLock::new(None));
            let worker_result = result.clone();
            let worker_url = url.clone();
            if thread::spawn("orbit-imagen-web", move || {
                let image = crate::apps::browser_engine::fetch_image_abs(&worker_url);
                *worker_result.lock() = Some(image);
            }).is_ok() {
                self.pending_images.push(PendingImageLoad { tab: tab_index, page_id, url, result });
            } else {
                self.tabs[tab_index].doc.finish_image_request(url, None);
                changed = true;
                break;
            }
        }

        let max_s = self.max_scroll.get();
        let tab = &mut self.tabs[self.active_tab];
        let vid_changed = tab.doc.tick_videos();
        // JavaScript: due timers / animation frames, then scripts inserted at runtime
        let gen0 = tab.doc.gen;
        if tab.js.has_timers() {
            tab.js.run_timers(&mut tab.doc);
        }
        let pend = core::mem::take(&mut tab.doc.pending_scripts);
        for code in pend {
            if let Err(e) = tab.js.eval_with_dom(&code, &mut tab.doc) {
                tab.js.push_console(format!("[{}] {}", tab.js.name(), e));
            }
            tab.js.fire_ready_events(&mut tab.doc);
        }
        if let Some(a) = tab.js.take_alert() {
            tab.js_alert = Some(a);
        }
        let mut js_changed = tab.doc.gen != gen0;
        if let Some(y) = tab.doc.scroll_req.take() {
            let ny = (y as i32).clamp(0, max_s.max(0));
            if ny != tab.scroll_y {
                tab.scroll_y = ny;
                js_changed = true;
            }
        }
        if let Some(u) = tab.doc.pending_nav.take() {
            // navigation requested by a timer: handled on the next input event with a context
            self.timer_nav = Some(u);
            js_changed = true;
        }
        changed || vid_changed || js_changed
    }

    /// Pointer moved (no button held) to (mx, my): updates :hover and fires
    /// mouseover / mouseout / mouseenter / mouseleave / mousemove. True if a repaint is needed.
    pub fn on_hover(&mut self, mx: i32, my: i32) -> bool {
        let vp = self.last_vp.get();
        let tab = &mut self.tabs[self.active_tab];
        let scroll_y = tab.scroll_y as f32;
        let (px, py) = ((mx - vp.x) as f32, (my - vp.y) as f32);
        let hit = if vp.contains(mx, my) { tab.doc.hit(vp.w as f32, vp.h as f32, px, py, scroll_y) } else { None };
        let gen0 = tab.doc.gen;
        let prev = tab.doc.hovered;
        let mut changed = tab.doc.set_hover(hit);
        let now = tab.doc.hovered;
        if !vp.contains(mx, my) && prev.is_none() {
            return changed;
        }
        let coords = [
            ("clientX", JsVal::Num(px as f64)),
            ("clientY", JsVal::Num(py as f64)),
            ("pageX", JsVal::Num(px as f64)),
            ("pageY", JsVal::Num((py + scroll_y) as f64)),
            ("screenX", JsVal::Num(mx as f64)),
            ("screenY", JsVal::Num(my as f64)),
            ("x", JsVal::Num(px as f64)),
            ("y", JsVal::Num(py as f64)),
            ("button", JsVal::Num(0.0)),
            ("buttons", JsVal::Num(0.0)),
        ];
        let ids_of = |doc: &crate::web::Page, n: usize| -> Vec<String> { doc.ancestors(n).iter().map(|a| format!("__o{}", a)).collect() };
        if prev != now {
            let old_chain: Vec<usize> = prev.map(|p| tab.doc.ancestors(p)).unwrap_or_default();
            let new_chain: Vec<usize> = now.map(|p| tab.doc.ancestors(p)).unwrap_or_default();
            if let Some(p) = prev {
                if p < tab.doc.dom.nodes.len() {
                    let ids = ids_of(&tab.doc, p);
                    tab.js.dispatch_event(&ids, "pointerout", &coords, &mut tab.doc);
                    tab.js.dispatch_event(&ids, "mouseout", &coords, &mut tab.doc);
                }
            }
            // leave events (no bubbling) for nodes no longer under the pointer, innermost first
            for &a in old_chain.iter().filter(|a| !new_chain.contains(a)) {
                if a < tab.doc.dom.nodes.len() {
                    let ids = alloc::vec![format!("__o{}", a)];
                    tab.js.dispatch_event(&ids, "pointerleave", &coords, &mut tab.doc);
                    tab.js.dispatch_event(&ids, "mouseleave", &coords, &mut tab.doc);
                }
            }
            if let Some(n) = now {
                let ids = ids_of(&tab.doc, n);
                tab.js.dispatch_event(&ids, "pointerover", &coords, &mut tab.doc);
                tab.js.dispatch_event(&ids, "mouseover", &coords, &mut tab.doc);
            }
            // enter events, outermost first
            for &a in new_chain.iter().rev().filter(|a| !old_chain.contains(a)) {
                let ids = alloc::vec![format!("__o{}", a)];
                tab.js.dispatch_event(&ids, "pointerenter", &coords, &mut tab.doc);
                tab.js.dispatch_event(&ids, "mouseenter", &coords, &mut tab.doc);
            }
        }
        if let Some(n) = now {
            let ids = ids_of(&tab.doc, n);
            tab.js.dispatch_event(&ids, "pointermove", &coords, &mut tab.doc);
            tab.js.dispatch_event(&ids, "mousemove", &coords, &mut tab.doc);
        }
        if let Some(a) = tab.js.take_alert() {
            tab.js_alert = Some(a);
            changed = true;
        }
        changed || tab.doc.gen != gen0
    }

    /// Mouse button released: clears :active.
    pub fn on_mouse_up(&mut self) {
        let tab = &mut self.tabs[self.active_tab];
        tab.doc.set_active(None);
    }

    fn run_js(&mut self, code: &str) {
        let tab = &mut self.tabs[self.active_tab];
        if let Err(e) = tab.js.eval_with_dom(code, &mut tab.doc) {
            tab.js.push_console(format!("[Error] {}", e));
        }
        if let Some(a) = tab.js.take_alert() {
            tab.js_alert = Some(a);
        }
    }

    fn submit_form_of(&mut self, n: usize, ctx: &AppContext) {
        {
            let tab = &mut self.tabs[self.active_tab];
            if let Some(f) = tab.doc.form_of(n) {
                let ids: Vec<String> = tab.doc.ancestors(f).iter().map(|a| format!("__o{}", a)).collect();
                let prevented = tab.js.dispatch_event(&ids, "submit", &[], &mut tab.doc);
                if let Some(a) = tab.js.take_alert() {
                    tab.js_alert = Some(a);
                }
                if prevented {
                    self.follow_pending_nav(ctx);
                    return;
                }
            }
        }
        let (onsubmit, url) = {
            let doc = &self.tabs[self.active_tab].doc;
            let form = doc.form_of(n);
            let on = form.and_then(|f| doc.dom.attr(f, "onsubmit").map(String::from));
            (on, doc.form_submission(n, Some(n)))
        };
        if let Some(js) = onsubmit {
            self.run_js(&js);
            self.follow_pending_nav(ctx);
            if js.contains("return false") || js.contains("preventDefault") {
                return;
            }
        }
        // Re-read the fields: the submit handler may have filled hidden inputs (tokens…).
        let sub = self.tabs[self.active_tab].doc.form_submission(n, Some(n)).or(url);
        if let Some(s) = sub {
            if s.method == "POST" {
                self.navigate_inner_ex(&s.url.clone(), Some(&s), ctx);
                self.follow_pending_nav(ctx);
            } else {
                self.navigate(&s.url, ctx);
            }
        }
    }

    fn click_node(&mut self, hit: Option<usize>, ctx: &AppContext) {
        let Some(n) = hit else {
            self.tabs[self.active_tab].doc.set_focus(None);
            return;
        };
        // JS: listeners + inline onclick, bubbling from the target up.
        let chain = self.tabs[self.active_tab].doc.ancestors(n);
        let mut cancel_default = false;
        {
            let ids: Vec<String> = chain.iter().map(|a| format!("__o{}", a)).collect();
            let tab = &mut self.tabs[self.active_tab];
            let (cx, cy, pgy) = self.last_click;
            let coords = [
                ("clientX", JsVal::Num(cx as f64)),
                ("clientY", JsVal::Num(cy as f64)),
                ("pageX", JsVal::Num(cx as f64)),
                ("pageY", JsVal::Num(pgy as f64)),
                ("x", JsVal::Num(cx as f64)),
                ("y", JsVal::Num(cy as f64)),
                ("offsetX", JsVal::Num(cx as f64)),
                ("offsetY", JsVal::Num(cy as f64)),
                ("button", JsVal::Num(0.0)),
                ("buttons", JsVal::Num(1.0)),
                ("detail", JsVal::Num(1.0)),
            ];
            for ev in ["pointerdown", "mousedown", "pointerup", "mouseup"] {
                tab.js.dispatch_event(&ids, ev, &coords, &mut tab.doc);
            }
            if tab.js.dispatch_event(&ids, "click", &coords, &mut tab.doc) {
                cancel_default = true;
            }
            if let Some(al) = tab.js.take_alert() {
                tab.js_alert = Some(al);
            }
        }
        for &a in &chain {
            let inline = self.tabs[self.active_tab].doc.dom.attr(a, "onclick").map(String::from);
            if let Some(code) = inline {
                if code.contains("return false") {
                    cancel_default = true;
                }
                // inline handlers run with `this` = element and an `event` object
                let wrapped = format!(
                    "(function(event){{\n{}\n}}).call(document.getElementById('__o{}'), {{type:'click', target: document.getElementById('__o{}'), preventDefault: function(){{}}, stopPropagation: function(){{}}}})",
                    code, a, n
                );
                let tab = &mut self.tabs[self.active_tab];
                match tab.js.eval_with_dom(&wrapped, &mut tab.doc) {
                    Ok(JsVal::Bool(false)) => cancel_default = true,
                    Ok(_) => {}
                    Err(e) => tab.js.push_console(format!("[Error] {}", e)),
                }
                if let Some(al) = tab.js.take_alert() {
                    tab.js_alert = Some(al);
                }
            }
        }
        if self.tabs[self.active_tab].doc.pending_nav.is_some() {
            self.follow_pending_nav(ctx);
            return;
        }
        if cancel_default {
            return;
        }
        // Default actions.
        let doc = &mut self.tabs[self.active_tab].doc;
        let mut target = n;
        // <label for=…> / wrapping label → its control
        for &a in &chain {
            if doc.dom.tag(a) == "label" {
                if let Some(f) = doc.dom.attr(a, "for").and_then(|id| doc.dom.find_by_id(id)) {
                    target = f;
                } else if let Some(c) = doc.dom.find(a, &|d: &crate::web::dom::Dom, x| matches!(d.tag(x), "input" | "select" | "textarea")) {
                    target = c;
                }
                break;
            }
        }
        let tag = String::from(doc.dom.tag(target));
        let ty = doc.dom.attr(target, "type").unwrap_or("").to_ascii_lowercase();
        if doc.is_text_input(target) {
            doc.set_focus(Some(target));
            return;
        }
        if tag == "input" && (ty == "checkbox" || ty == "radio") {
            doc.toggle_check(target);
            return;
        }
        if tag == "select" {
            // cycle to the next option
            let opts = doc.dom.find_all(target, &|d: &crate::web::dom::Dom, x| d.tag(x) == "option");
            if !opts.is_empty() {
                let cur = opts.iter().position(|&o| doc.dom.attr(o, "selected").is_some()).unwrap_or(0);
                let next = (cur + 1) % opts.len();
                for &o in &opts {
                    if let Some(e) = doc.dom.elem_mut(o) {
                        e.remove_attr("selected");
                    }
                }
                if let Some(e) = doc.dom.elem_mut(opts[next]) {
                    e.set_attr("selected", "");
                }
                doc.values.remove(&target);
                doc.invalidate();
            }
            return;
        }
        if doc.toggle_details(n) {
            return;
        }
        doc.set_focus(None);
        if let Some((_, href)) = doc.link_at(n) {
            if let Some(code) = href.strip_prefix("javascript:") {
                let code = String::from(code);
                self.run_js(&code);
                self.follow_pending_nav(ctx);
                return;
            }
            if let Some(frag) = href.strip_prefix('#') {
                let vp = self.last_vp.get();
                let tab = &mut self.tabs[self.active_tab];
                tab.doc.set_target_fragment(frag);
                if frag.is_empty() {
                    tab.scroll_y = 0;
                } else if let Some(y) = tab.doc.anchor_y(vp.w as f32, vp.h as f32, frag) {
                    tab.scroll_y = (y as i32).clamp(0, (self.max_scroll.get().max(y as i32)).max(0));
                }
                return;
            }
            if !href.is_empty() {
                self.navigate(&href, ctx);
            }
            return;
        }
        // submit buttons
        let is_submit = (tag == "button" && (ty.is_empty() || ty == "submit")) || (tag == "input" && (ty == "submit" || ty == "image"));
        let btn = if is_submit { Some(target) } else { chain.iter().copied().find(|&a| doc.dom.tag(a) == "button" && matches!(doc.dom.attr(a, "type").unwrap_or("submit"), "submit")) };
        if let Some(b) = btn {
            self.maybe_prompt_save_password(Some(b));
            if self.tabs[self.active_tab].doc.form_of(b).is_some() {
                self.submit_form_of(b, ctx);
            }
        } else if tag == "button" || (tag == "input" && ty == "button") {
            self.maybe_prompt_save_password(Some(target));
        }
    }

    fn ks_hit(&self, r: Rect, hit: KsBrowserHit) {
        self.ks_hits.borrow_mut().push((r, hit));
    }

    fn maybe_prompt_save_password(&mut self, near: Option<usize>) {
        if !prefs::has_password() {
            return;
        }
        let tab = &self.tabs[self.active_tab];
        let host = keysafe::extract_host(&tab.doc.url);
        if host.is_empty() {
            return;
        }
        let Some((user, pass)) = extract_page_credentials(&tab.doc, near) else {
            return;
        };
        if keysafe::has_exact_entry(&host, &user, &pass) {
            return;
        }
        self.ks_save_prompt = Some(KsSavePrompt {
            host,
            url: tab.doc.url.clone(),
            username: user,
            password: pass,
            os_pass: String::new(),
            err: None,
        });
        self.ks_save_focused = false;
    }

    fn handle_ks_hit(&mut self, hit: KsBrowserHit, _ctx: &AppContext) -> AppAction {
        match hit {
            KsBrowserHit::BannerInput => {
                self.ks_save_focused = true;
                self.url_focused = false;
                self.js_console_focused = false;
            }
            KsBrowserHit::BannerDismiss => {
                self.ks_save_prompt = None;
                self.ks_save_focused = false;
            }
            KsBrowserHit::BannerSave => {
                if let Some(mut p) = self.ks_save_prompt.take() {
                    let res = if keysafe::is_unlocked() {
                        keysafe::upsert_entry(
                            EntryKind::Web,
                            &p.host,
                            &p.url,
                            &p.username,
                            &p.password,
                            "",
                            "Orbit",
                        )
                    } else {
                        keysafe::save_with_password(
                            &p.os_pass,
                            EntryKind::Web,
                            &p.host,
                            &p.url,
                            &p.username,
                            &p.password,
                            "",
                            "Orbit",
                        )
                    };
                    if let Err(e) = res {
                        p.os_pass.clear();
                        p.err = Some(e);
                        self.ks_save_prompt = Some(p);
                        self.ks_save_focused = true;
                    } else {
                        self.ks_save_focused = false;
                        crate::notifications::push_with_action(
                            "orbit_keysafe",
                            "Orbit · Llavero",
                            "Contraseña guardada",
                            &format!("Credencial de {} cifrada en Llavero.", p.host),
                            crate::notifications::NotifKind::Success,
                            Some(AppId::Vault),
                            None,
                        );
                    }
                }
            }
            KsBrowserHit::PopoverInput => {
                self.ks_unlock_focused = true;
                self.url_focused = false;
                self.js_console_focused = false;
            }
            KsBrowserHit::PopoverUnlock => {
                let pass = core::mem::take(&mut self.ks_unlock_input);
                match keysafe::unlock(&pass) {
                    Ok(()) => {
                        self.ks_unlock_err = "";
                        self.ks_unlock_focused = false;
                    }
                    Err(e) => {
                        self.ks_unlock_err = e;
                        self.ks_unlock_focused = true;
                    }
                }
            }
            KsBrowserHit::PopoverFill(id) => {
                if let Some(entries) = keysafe::list_entries() {
                    if let Some(e) = entries.into_iter().find(|x| x.id == id) {
                        let tab = &mut self.tabs[self.active_tab];
                        autofill_page_credentials(tab, &e.username, &e.password);
                    }
                }
                self.ks_popover_open = false;
                self.ks_unlock_focused = false;
            }
            KsBrowserHit::PopoverSaveCurrent => {
                self.maybe_prompt_save_password(None);
                self.ks_popover_open = false;
            }
            KsBrowserHit::PopoverOpenApp => {
                self.ks_popover_open = false;
                self.ks_unlock_focused = false;
                return AppAction::OpenApp(AppId::Vault);
            }
        }
        AppAction::None
    }

    fn render_ks_save_banner(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        top_y: i32,
        prompt: &KsSavePrompt,
        theme: &Theme,
        ctx: &AppContext,
    ) {
        let r = Rect::new(rect.x + 12, rect.y + top_y + 4, (rect.w - 24).max(200), 30);
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.surface_elevated);
        stroke_rounded_rect(
            canvas,
            r.x,
            r.y,
            r.w,
            r.h,
            8,
            if prompt.err.is_some() { Color::rgb(248, 113, 113) } else { theme.accent.with_alpha(180) },
        );

        let unlocked = keysafe::is_unlocked();
        let right_reserved = if unlocked { 164 } else { 300 };
        let label = if let Some(err) = prompt.err {
            format!("Llavero: {}", err)
        } else if prompt.username.is_empty() {
            format!("Llavero: ¿Guardar contraseña para {}?", prompt.host)
        } else {
            format!("Llavero: ¿Guardar clave de {} ({})?", prompt.host, prompt.username)
        };
        draw_text_clipped(
            canvas,
            r.x + 10,
            r.y + 8,
            (r.w - right_reserved - 16).max(60),
            &label,
            FontStyle::Ui12,
            if prompt.err.is_some() { Color::rgb(248, 113, 113) } else { theme.text_primary },
        );

        let dis_r = Rect::new(r.right() - 74, r.y + 4, 68, 22);
        fill_rounded_rect(canvas, dis_r.x, dis_r.y, dis_r.w, dis_r.h, 6, theme.divider);
        let dw = measure_text("Ahora no", FontStyle::Ui12).0;
        draw_text(canvas, dis_r.x + (dis_r.w - dw) / 2, dis_r.y + 4, "Ahora no", FontStyle::Ui12, theme.text_primary);
        self.ks_hit(dis_r, KsBrowserHit::BannerDismiss);

        if unlocked {
            let save_r = Rect::new(dis_r.x - 82, r.y + 4, 76, 22);
            fill_rounded_rect(canvas, save_r.x, save_r.y, save_r.w, save_r.h, 6, theme.accent);
            let sw = measure_text("Guardar", FontStyle::Ui12).0;
            draw_text(canvas, save_r.x + (save_r.w - sw) / 2, save_r.y + 4, "Guardar", FontStyle::Ui12, Color::WHITE);
            self.ks_hit(save_r, KsBrowserHit::BannerSave);
        } else {
            let save_r = Rect::new(dis_r.x - 100, r.y + 4, 94, 22);
            fill_rounded_rect(canvas, save_r.x, save_r.y, save_r.w, save_r.h, 6, theme.accent);
            let sw = measure_text("Desbl. y guardar", FontStyle::Ui12).0.min(save_r.w - 6);
            draw_text_clipped(canvas, save_r.x + (save_r.w - sw) / 2, save_r.y + 4, save_r.w - 6, "Desbl. y guardar", FontStyle::Ui12, Color::WHITE);
            self.ks_hit(save_r, KsBrowserHit::BannerSave);

            let inp_r = Rect::new(save_r.x - 126, r.y + 4, 120, 22);
            fill_rounded_rect(canvas, inp_r.x, inp_r.y, inp_r.w, inp_r.h, 6, theme.window_bg);
            stroke_rounded_rect(
                canvas,
                inp_r.x,
                inp_r.y,
                inp_r.w,
                inp_r.h,
                6,
                if self.ks_save_focused { theme.accent } else { theme.divider },
            );
            let dots = "•".repeat(prompt.os_pass.chars().count());
            let shown = if dots.is_empty() { "Contraseña OS" } else { dots.as_str() };
            draw_text_clipped(
                canvas,
                inp_r.x + 6,
                inp_r.y + 4,
                inp_r.w - 12,
                shown,
                FontStyle::Ui12,
                if dots.is_empty() { theme.text_muted } else { theme.text_primary },
            );
            if self.ks_save_focused && ctx.cursor_blink_on {
                let tw = if dots.is_empty() { 0 } else { measure_text(&dots, FontStyle::Ui12).0.min(inp_r.w - 12) };
                canvas.fill_rect(inp_r.x + 6 + tw + 1, inp_r.y + 4, 2, 14, theme.accent);
            }
            self.ks_hit(inp_r, KsBrowserHit::BannerInput);
        }
    }

    fn render_ks_popover(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        theme: &Theme,
        ctx: &AppContext,
        mx: i32,
        my: i32,
    ) {
        let cur_tab = &self.tabs[self.active_tab];
        let host = keysafe::extract_host(&cur_tab.doc.url);
        let has_pw = prefs::has_password();
        let unlocked = keysafe::is_unlocked();
        let matches = if unlocked && !host.is_empty() {
            keysafe::entries_for_host(&host).unwrap_or_default()
        } else {
            Vec::new()
        };
        let can_save_cur = unlocked && !host.is_empty() && extract_page_credentials(&cur_tab.doc, None).is_some();

        let pw = 304;
        let ph = if !has_pw {
            116
        } else if !unlocked {
            162
        } else {
            let list_h = (matches.len().min(4) as i32) * 38;
            let base = 96 + if list_h > 0 { list_h } else { 30 };
            base + if can_save_cur { 34 } else { 0 }
        };
        let anchor = Self::btn_keysafe_rect(rect);
        let px = (anchor.right() - pw).clamp(rect.x + 8, (rect.right() - pw - 8).max(rect.x + 8));
        let py = rect.y + TOOLBAR_H + 4;
        let card = Rect::new(px, py, pw, ph);

        fill_rounded_rect(canvas, card.x + 2, card.y + 4, card.w, card.h, 12, Color::rgba(0, 0, 0, 95));
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 12, theme.window_bg);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 12, theme.divider);

        let title = if host.is_empty() {
            String::from("Llavero")
        } else {
            format!("Llavero • {}", host)
        };
        draw_text_clipped(canvas, card.x + 14, card.y + 12, card.w - 28, &title, FontStyle::Ui14Bold, theme.text_primary);
        canvas.fill_rect(card.x + 12, card.y + 36, card.w - 24, 1, theme.divider);

        let mut cy = card.y + 44;
        if !has_pw {
            draw_text_clipped(
                canvas,
                card.x + 14,
                cy,
                card.w - 28,
                "Configura tu contraseña en Ajustes → Seguridad.",
                FontStyle::Ui12,
                theme.text_secondary,
            );
        } else if !unlocked {
            draw_text(canvas, card.x + 14, cy, "Introduce tu contraseña de OrbytOS:", FontStyle::Ui12, theme.text_secondary);
            cy += 20;
            let inp_r = Rect::new(card.x + 14, cy, card.w - 28, 28);
            fill_rounded_rect(canvas, inp_r.x, inp_r.y, inp_r.w, inp_r.h, 7, theme.surface_elevated);
            stroke_rounded_rect(
                canvas,
                inp_r.x,
                inp_r.y,
                inp_r.w,
                inp_r.h,
                7,
                if self.ks_unlock_focused { theme.accent } else { theme.divider },
            );
            let dots = "•".repeat(self.ks_unlock_input.chars().count());
            let shown = if dots.is_empty() { "Contraseña" } else { dots.as_str() };
            draw_text_clipped(
                canvas,
                inp_r.x + 8,
                inp_r.y + 7,
                inp_r.w - 16,
                shown,
                FontStyle::Ui12,
                if dots.is_empty() { theme.text_muted } else { theme.text_primary },
            );
            if self.ks_unlock_focused && ctx.cursor_blink_on {
                let tw = if dots.is_empty() { 0 } else { measure_text(&dots, FontStyle::Ui12).0.min(inp_r.w - 16) };
                canvas.fill_rect(inp_r.x + 8 + tw + 1, inp_r.y + 6, 2, 16, theme.accent);
            }
            self.ks_hit(inp_r, KsBrowserHit::PopoverInput);
            cy += 34;

            let btn_r = Rect::new(card.x + 14, cy, card.w - 28, 26);
            fill_rounded_rect(canvas, btn_r.x, btn_r.y, btn_r.w, btn_r.h, 7, theme.accent);
            let bw = measure_text("Desbloquear Llavero", FontStyle::Ui12).0;
            draw_text(canvas, btn_r.x + (btn_r.w - bw) / 2, btn_r.y + 6, "Desbloquear Llavero", FontStyle::Ui12, Color::WHITE);
            self.ks_hit(btn_r, KsBrowserHit::PopoverUnlock);

            if !self.ks_unlock_err.is_empty() {
                draw_text_clipped(canvas, card.x + 14, cy + 30, card.w - 28, self.ks_unlock_err, FontStyle::Ui12, Color::rgb(248, 113, 113));
            }
        } else {
            if matches.is_empty() {
                let msg = if host.is_empty() {
                    "Abre un sitio web para autocompletar"
                } else {
                    "Sin claves guardadas para este sitio"
                };
                draw_text_clipped(canvas, card.x + 14, cy + 4, card.w - 28, msg, FontStyle::Ui12, theme.text_muted);
                cy += 30;
            } else {
                for e in matches.iter().take(4) {
                    let rr = Rect::new(card.x + 10, cy, card.w - 20, 34);
                    if rr.contains(mx, my) {
                        fill_rounded_rect(canvas, rr.x, rr.y, rr.w, rr.h, 7, theme.accent.with_alpha(38));
                    } else {
                        fill_rounded_rect(canvas, rr.x, rr.y, rr.w, rr.h, 7, theme.surface_elevated);
                    }
                    let u_lbl = if e.username.is_empty() { "(sin usuario)" } else { e.username.as_str() };
                    draw_text_clipped(canvas, rr.x + 10, rr.y + 4, rr.w - 90, &e.service, FontStyle::Ui12, theme.text_primary);
                    draw_text_clipped(canvas, rr.x + 10, rr.y + 18, rr.w - 90, u_lbl, FontStyle::Ui12, theme.text_secondary);
                    let fill_txt = "Rellenar";
                    let fw = measure_text(fill_txt, FontStyle::Ui12).0;
                    draw_text(canvas, rr.right() - fw - 10, rr.y + 10, fill_txt, FontStyle::Ui12, theme.accent);
                    self.ks_hit(rr, KsBrowserHit::PopoverFill(e.id));
                    cy += 38;
                }
            }
            if can_save_cur {
                let sv_r = Rect::new(card.x + 14, cy, card.w - 28, 26);
                fill_rounded_rect(canvas, sv_r.x, sv_r.y, sv_r.w, sv_r.h, 7, theme.accent.with_alpha(34));
                stroke_rounded_rect(canvas, sv_r.x, sv_r.y, sv_r.w, sv_r.h, 7, theme.accent.with_alpha(150));
                let sl = "Guardar contraseña de esta página";
                let sw = measure_text(sl, FontStyle::Ui12).0;
                draw_text(canvas, sv_r.x + (sv_r.w - sw) / 2, sv_r.y + 6, sl, FontStyle::Ui12, theme.accent);
                self.ks_hit(sv_r, KsBrowserHit::PopoverSaveCurrent);
            }
        }

        let open_r = Rect::new(card.x + 14, card.bottom() - 34, card.w - 28, 24);
        fill_rounded_rect(canvas, open_r.x, open_r.y, open_r.w, open_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, open_r.x, open_r.y, open_r.w, open_r.h, 7, theme.divider);
        let ol = "Abrir Llavero";
        let ow = measure_text(ol, FontStyle::Ui12).0;
        draw_text(canvas, open_r.x + (open_r.w - ow) / 2, open_r.y + 5, ol, FontStyle::Ui12, theme.text_primary);
        self.ks_hit(open_r, KsBrowserHit::PopoverOpenApp);
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_s = self.max_scroll.get();
        let tab = &mut self.tabs[self.active_tab];
        tab.scroll_y = (tab.scroll_y + delta * 60).clamp(0, (max_s).max(0));
    }
}

fn find_credential_nodes(doc: &HtmlDoc, near: Option<usize>) -> (Option<usize>, Option<usize>) {
    let scope = near.and_then(|n| doc.form_of(n)).unwrap_or(doc.dom.html);
    let inputs = doc.dom.find_all(scope, &|d: &crate::web::dom::Dom, x| d.tag(x) == "input");
    let pass_node = inputs.iter().copied().find(|&x| {
        doc.dom
            .attr(x, "type")
            .unwrap_or("")
            .eq_ignore_ascii_case("password")
    });
    let Some(pw_n) = pass_node else {
        return (None, None);
    };
    let mut best_user: Option<(i32, usize)> = None;
    for &x in &inputs {
        if x == pw_n {
            break;
        }
        let ty = doc.dom.attr(x, "type").unwrap_or("").to_ascii_lowercase();
        if !matches!(ty.as_str(), "" | "text" | "email" | "tel" | "search") {
            continue;
        }
        let mut score = 1i32;
        if ty == "email" {
            score += 4;
        }
        for attr in ["name", "id", "autocomplete", "placeholder"] {
            if let Some(v) = doc.dom.attr(x, attr) {
                let vl = v.to_ascii_lowercase();
                if vl.contains("mail") || vl.contains("user") || vl.contains("login") || vl.contains("correo") || vl.contains("usuario") {
                    score += 5;
                }
            }
        }
        if best_user.map_or(true, |(s, _)| score >= s) {
            best_user = Some((score, x));
        }
    }
    (best_user.map(|(_, n)| n), Some(pw_n))
}

fn extract_page_credentials(doc: &HtmlDoc, near: Option<usize>) -> Option<(String, String)> {
    let (user_n, pass_n) = find_credential_nodes(doc, near);
    let pw_n = pass_n?;
    let pass = doc.value_of(pw_n);
    if pass.is_empty() {
        return None;
    }
    let user = user_n.map(|u| doc.value_of(u)).unwrap_or_default();
    Some((String::from(user.trim()), pass))
}

fn autofill_page_credentials(tab: &mut BrowserTab, username: &str, password: &str) -> bool {
    let (user_n, pass_n) = find_credential_nodes(&tab.doc, None);
    let mut filled = false;
    if let Some(un) = user_n {
        if !username.is_empty() {
            tab.doc.set_value(un, String::from(username));
            let ids: Vec<String> = tab.doc.ancestors(un).iter().map(|a| format!("__o{}", a)).collect();
            tab.js.dispatch_event(&ids, "input", &[], &mut tab.doc);
            tab.js.dispatch_event(&ids, "change", &[], &mut tab.doc);
            filled = true;
        }
    }
    if let Some(pn) = pass_n {
        if !password.is_empty() {
            tab.doc.set_value(pn, String::from(password));
            let ids: Vec<String> = tab.doc.ancestors(pn).iter().map(|a| format!("__o{}", a)).collect();
            tab.js.dispatch_event(&ids, "input", &[], &mut tab.doc);
            tab.js.dispatch_event(&ids, "change", &[], &mut tab.doc);
            filled = true;
        }
    }
    filled
}

#[allow(dead_code)]
fn encode_q(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            out.push(*b as char);
        } else if *b == b' ' {
            out.push('+');
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

fn char_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(i, _)| i)
        .unwrap_or(s.len())
}

fn display_host(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let clean = host.strip_prefix("www.").unwrap_or(host);
        if !clean.is_empty() {
            return String::from(clean);
        }
    }
    String::from(url)
}

fn stroke_arc_aa(
    canvas: &mut Canvas,
    cx: i32,
    cy: i32,
    r_px: i32,
    half_thick_16: i32,
    top_right_gap: bool,
    top_half_only: bool,
    color: Color,
) {
    if r_px <= 0 || color.a == 0 {
        return;
    }
    let cx16 = (cx as i64) * 16 + 8;
    let cy16 = (cy as i64) * 16 + 8;
    let r16 = (r_px as i64) * 16;
    let ht = half_thick_16 as i64;
    let pad = r_px + 2;
    let clip = canvas.clip().intersect(Rect::new(cx - pad, cy - pad, pad * 2 + 1, pad * 2 + 1));
    for py in clip.y..clip.bottom() {
        let dy = (py as i64) * 16 + 8 - cy16;
        if top_half_only && dy > 2 {
            continue;
        }
        let dy2 = dy * dy;
        for px in clip.x..clip.right() {
            let dx = (px as i64) * 16 + 8 - cx16;
            if top_right_gap && dx > 0 && dy > -(dx * 9) / 10 && dy < (dx * 3) / 10 {
                continue;
            }
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let sd = (dist - r16).abs() - ht;
            if sd < 8 {
                let cov = if sd <= -8 { 255 } else { (((8 - sd) * 255) / 16) as u8 };
                if cov > 0 {
                    canvas.blend_pixel(px, py, color, cov);
                }
            }
        }
    }
}

fn draw_icon_sidebar(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    let rx = cx - 7;
    let ry = cy - 5;
    stroke_rounded_rect(canvas, rx, ry, 15, 11, 2, color);
    canvas.fill_rect_alpha(rx + 5, ry + 1, 1, 9, color);
    canvas.fill_rect_alpha(rx + 2, ry + 3, 2, 1, color);
    canvas.fill_rect_alpha(rx + 2, ry + 5, 2, 1, color);
    canvas.fill_rect_alpha(rx + 2, ry + 7, 2, 1, color);
}

fn draw_icon_chevron_left(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx + 2, cy - 5, cx - 3, cy, 24, color);
    draw_line_aa(canvas, cx - 3, cy, cx + 2, cy + 5, 24, color);
}

fn draw_icon_chevron_right(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx - 2, cy - 5, cx + 3, cy, 24, color);
    draw_line_aa(canvas, cx + 3, cy, cx - 2, cy + 5, 24, color);
}

fn draw_icon_home(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx - 6, cy, cx, cy - 5, 20, color);
    draw_line_aa(canvas, cx, cy - 5, cx + 6, cy, 20, color);
    draw_line_aa(canvas, cx - 4, cy - 1, cx - 4, cy + 5, 18, color);
    draw_line_aa(canvas, cx + 4, cy - 1, cx + 4, cy + 5, 18, color);
    draw_line_aa(canvas, cx - 4, cy + 5, cx - 1, cy + 5, 18, color);
    draw_line_aa(canvas, cx + 1, cy + 5, cx + 4, cy + 5, 18, color);
    draw_line_aa(canvas, cx - 1, cy + 5, cx - 1, cy + 2, 16, color);
    draw_line_aa(canvas, cx + 1, cy + 5, cx + 1, cy + 2, 16, color);
    canvas.fill_rect_alpha(cx - 1, cy + 1, 3, 1, color);
}

fn draw_icon_key(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    stroke_circle_subpixel(canvas, (cx - 3) * 16 + 8, cy * 16 + 8, 3 * 16, 11, color);
    draw_line_aa(canvas, cx, cy, cx + 6, cy, 20, color);
    draw_line_aa(canvas, cx + 3, cy, cx + 3, cy + 3, 18, color);
    draw_line_aa(canvas, cx + 6, cy, cx + 6, cy + 3, 18, color);
}

fn draw_icon_lock(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    stroke_arc_aa(canvas, cx, cy - 2, 3, 10, false, true, color);
    fill_rounded_rect(canvas, cx - 4, cy - 1, 9, 6, 2, color);
    canvas.fill_rect_alpha(cx, cy + 1, 1, 2, Color::rgba(0, 0, 0, 140));
}

fn draw_icon_search(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    stroke_circle_subpixel(canvas, (cx - 1) * 16 + 8, (cy - 1) * 16 + 8, 4 * 16, 11, color);
    draw_line_aa(canvas, cx + 2, cy + 2, cx + 5, cy + 5, 20, color);
}

fn draw_icon_globe(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 5 * 16, 10, color);
    canvas.fill_rect_alpha(cx - 4, cy, 9, 1, color.with_alpha(190));
    canvas.fill_rect_alpha(cx, cy - 4, 1, 9, color.with_alpha(175));
}

fn draw_icon_reload(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    stroke_arc_aa(canvas, cx, cy + 1, 5, 11, true, false, color);
    draw_line_aa(canvas, cx + 4, cy - 3, cx + 4, cy - 6, 18, color);
    draw_line_aa(canvas, cx + 4, cy - 3, cx + 1, cy - 3, 18, color);
}

fn draw_icon_share(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx, cy + 1, cx, cy - 6, 20, color);
    draw_line_aa(canvas, cx - 3, cy - 3, cx, cy - 6, 20, color);
    draw_line_aa(canvas, cx, cy - 6, cx + 3, cy - 3, 20, color);
    draw_line_aa(canvas, cx - 4, cy - 1, cx - 5, cy - 1, 18, color);
    draw_line_aa(canvas, cx + 4, cy - 1, cx + 5, cy - 1, 18, color);
    draw_line_aa(canvas, cx - 5, cy - 1, cx - 5, cy + 5, 18, color);
    draw_line_aa(canvas, cx + 5, cy - 1, cx + 5, cy + 5, 18, color);
    draw_line_aa(canvas, cx - 5, cy + 5, cx + 5, cy + 5, 18, color);
}

fn draw_icon_code(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx - 4, cy - 3, cx - 7, cy, 19, color);
    draw_line_aa(canvas, cx - 7, cy, cx - 4, cy + 3, 19, color);
    draw_line_aa(canvas, cx + 1, cy - 4, cx - 1, cy + 4, 18, color);
    draw_line_aa(canvas, cx + 4, cy - 3, cx + 7, cy, 19, color);
    draw_line_aa(canvas, cx + 7, cy, cx + 4, cy + 3, 19, color);
}

fn draw_icon_plus(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx - 5, cy, cx + 5, cy, 22, color);
    draw_line_aa(canvas, cx, cy - 5, cx, cy + 5, 22, color);
}

fn draw_icon_star(canvas: &mut Canvas, cx: i32, cy: i32, filled: bool, color: Color) {
    let arms = [(0, -5), (5, -1), (3, 5), (-3, 5), (-5, -1)];
    for i in 0..5 {
        let (x0, y0) = arms[i];
        let (x1, y1) = arms[(i + 2) % 5];
        draw_line_aa(canvas, cx + x0, cy + y0, cx + x1, cy + y1, 16, color);
    }
    if filled {
        fill_circle_aa(canvas, cx, cy, 2, color);
    }
}

fn draw_icon_close_x(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx - 3, cy - 3, cx + 3, cy + 3, 18, color);
    draw_line_aa(canvas, cx - 3, cy + 3, cx + 3, cy - 3, 18, color);
}

fn draw_site_favicon(canvas: &mut Canvas, cx: i32, cy: i32, url: &str, theme: &Theme) {
    let bx = cx - 6;
    let by = cy - 6;
    let low = url.to_ascii_lowercase();
    if low.contains("youtube.com") || low.contains("youtu.be") {
        fill_rounded_rect(canvas, bx, by, 12, 12, 3, Color::rgb(230, 33, 23));
        canvas.fill_rect(cx - 2, cy - 3, 1, 7, Color::WHITE);
        canvas.fill_rect(cx - 1, cy - 2, 1, 5, Color::WHITE);
        canvas.fill_rect(cx, cy - 1, 2, 3, Color::WHITE);
        canvas.fill_rect(cx + 2, cy, 1, 1, Color::WHITE);
    } else if low.contains("javakit") {
        fill_rounded_rect(canvas, bx, by, 12, 12, 3, Color::rgb(139, 92, 246));
        canvas.fill_rect(cx - 3, cy + 2, 3, 1, Color::WHITE);
        canvas.fill_rect(cx, cy - 3, 1, 5, Color::WHITE);
        canvas.fill_rect(cx + 2, cy - 2, 2, 1, Color::WHITE);
    } else if low.contains("wikipedia") {
        let dark = theme.mode == ThemeMode::Dark;
        fill_rounded_rect(
            canvas,
            bx,
            by,
            12,
            12,
            3,
            if dark { Color::rgb(225, 228, 235) } else { Color::rgb(52, 56, 66) },
        );
        let ink = if dark { Color::rgb(28, 30, 36) } else { Color::WHITE };
        draw_line_aa(canvas, cx - 4, cy - 3, cx - 2, cy + 3, 15, ink);
        draw_line_aa(canvas, cx - 2, cy + 3, cx, cy - 1, 15, ink);
        draw_line_aa(canvas, cx, cy - 1, cx + 2, cy + 3, 15, ink);
        draw_line_aa(canvas, cx + 2, cy + 3, cx + 4, cy - 3, 15, ink);
    } else if low.contains("hardware") {
        fill_rounded_rect(canvas, bx, by, 12, 12, 3, Color::rgb(16, 185, 129));
        canvas.fill_rect(cx - 2, cy - 2, 5, 5, Color::WHITE);
    } else if low.starts_with("file://") {
        fill_rounded_rect(canvas, bx, by, 12, 12, 3, Color::rgb(56, 189, 248));
        canvas.fill_rect(cx - 4, cy - 2, 8, 5, Color::WHITE);
        canvas.fill_rect(cx - 4, cy - 3, 4, 2, Color::WHITE);
    } else if low == "orbyt://home" {
        fill_rounded_rect(canvas, bx, by, 12, 12, 3, Color::rgb(46, 134, 255));
        draw_line_aa(canvas, cx - 2, cy + 2, cx + 3, cy - 3, 18, Color::WHITE);
    } else {
        fill_rounded_rect(canvas, bx, by, 12, 12, 3, Color::rgb(72, 136, 238));
        draw_icon_globe(canvas, cx, cy, Color::WHITE);
    }
}

/// DOM `key`, `code` and legacy `keyCode` for a key press.
fn js_key_names(code: KeyCode, shift: bool) -> (String, String, f64) {
    let s = |x: &str| String::from(x);
    match code {
        KeyCode::Char(c) => {
            let key = if c == ' ' { s(" ") } else { String::from(c) };
            let up = c.to_ascii_uppercase();
            let (cd, kc) = if c.is_ascii_alphabetic() {
                (format!("Key{}", up), up as u32 as f64)
            } else if c.is_ascii_digit() {
                (format!("Digit{}", c), c as u32 as f64)
            } else if c == ' ' {
                (s("Space"), 32.0)
            } else {
                (s(""), c as u32 as f64)
            };
            let _ = shift;
            (key, cd, kc)
        }
        KeyCode::Enter => (s("Enter"), s("Enter"), 13.0),
        KeyCode::Backspace => (s("Backspace"), s("Backspace"), 8.0),
        KeyCode::Tab => (s("Tab"), s("Tab"), 9.0),
        KeyCode::Escape => (s("Escape"), s("Escape"), 27.0),
        KeyCode::Delete => (s("Delete"), s("Delete"), 46.0),
        KeyCode::Up => (s("ArrowUp"), s("ArrowUp"), 38.0),
        KeyCode::Down => (s("ArrowDown"), s("ArrowDown"), 40.0),
        KeyCode::Left => (s("ArrowLeft"), s("ArrowLeft"), 37.0),
        KeyCode::Right => (s("ArrowRight"), s("ArrowRight"), 39.0),
        KeyCode::Home => (s("Home"), s("Home"), 36.0),
        KeyCode::End => (s("End"), s("End"), 35.0),
        KeyCode::PageUp => (s("PageUp"), s("PageUp"), 33.0),
        KeyCode::PageDown => (s("PageDown"), s("PageDown"), 34.0),
        other => {
            let n = format!("{:?}", other);
            let kc = n.strip_prefix('F').and_then(|d| d.parse::<f64>().ok()).map(|d| 111.0 + d).unwrap_or(0.0);
            (n.clone(), n, kc)
        }
    }
}
