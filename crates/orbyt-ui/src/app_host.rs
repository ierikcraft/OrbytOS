//! Per-application thread host and offscreen surface compositor bridge.
//!
//! Each open window runs its `AppState` inside a dedicated kernel thread
//! (`app:<process>#<win_id>`), isolated with its own 512 KiB guarded stack.
//! The desktop compositor (main OS thread) communicates asynchronously via
//! `AppCmd` messages, reads the latest published `Arc<AppSurface>` without
//! blocking, and isolates any CPU fault in an app thread without crashing OrbytOS.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::KeyEvent;
use orbyt_kernel::{thread, timer};

use crate::apps::settings::{SettingsApp, SettingsTab};
use crate::apps::{AppAction, AppContext, AppId, AppState};
use crate::context_menu::ContextAction;
use crate::orbytscript::AppWindowInfo;
use crate::theme::Theme;

pub struct AppSurface {
    pub w: i32,
    pub h: i32,
    pub pixels: Vec<u32>,
    pub seq: u64,
}

#[derive(Clone, Default)]
pub struct AppSnapshot {
    pub is_loading: bool,
    pub clock_open: bool,
    pub clock_fast: bool,
    pub oreo_animating: bool,
    pub oreo_running: bool,
    pub linux_win_id: Option<u32>,
    pub has_selection: bool,
    pub in_system: bool,
    pub can_rename: bool,
    pub has_selected_image: bool,
    pub has_selected_file: bool,
    pub can_compress: bool,
    pub has_selected_zip: bool,
    pub browser_can_back: bool,
    pub explorer_modal: bool,
    pub explorer_toolbar_hits: Vec<Rect>,
    pub select_seq: u64,
}

pub enum AppCmd {
    MouseDown { x: i32, y: i32, ctx: AppContext },
    MouseDrag { x: i32, y: i32 },
    MouseUp,
    MouseHover { x: i32, y: i32 },
    Key { key: KeyEvent, ctx: AppContext },
    Scroll { x: i32, y: i32, delta: i32, ctx: AppContext },
    Resize { w: i32, h: i32 },
    SetMinimized(bool),
    UpdateCtx(AppContext),
    SyncWindowInfo(AppWindowInfo),
    Refresh,
    Copy,
    Cut,
    Paste,
    DropOnTrash,
    OpenSettingsTab(SettingsTab),
    OpenNoteFile(String),
    OpenPhotoFile(String),
    OpenAudioFile(String),
    OpenPdfFile(String),
    OpenZipFile(String),
    OpenExplorerDir(String),
    OpenBrowserUrl(String),
    DolphinDownload(String),
    CraftCreateProject { name: String, desc: String, code: Option<String> },
    ContextSelectAt { x: i32, y: i32, w: i32, h: i32 },
    ContextMenu(ContextAction, AppContext),
    Shutdown,
}

struct AppShared {
    name: String,
    inbox: SpinLock<VecDeque<AppCmd>>,
    outbox: SpinLock<VecDeque<AppAction>>,
    rion_requests: SpinLock<VecDeque<String>>,
    surface: SpinLock<Option<Arc<AppSurface>>>,
    surface_seq: AtomicU64,
    snap: SpinLock<AppSnapshot>,
    alive: AtomicBool,
    /// Uptime (ms) when the app's loop last came round: it stops moving when the app hangs.
    beat: AtomicU64,
    /// Uptime (ms) of the oldest click or key it has not drawn an answer to (0: none).
    asked: AtomicU64,
}

pub struct AppHost {
    pub thread_id: u32,
    pub app_id: AppId,
    pub unified_toolbar: bool,
    shared: Arc<AppShared>,
}

impl AppHost {
    pub fn spawn<F>(
        win_id: u32,
        app_id: AppId,
        unified_toolbar: bool,
        w: i32,
        h: i32,
        fmt: PixelFormat,
        initial_ctx: AppContext,
        factory: F,
    ) -> Self
    where
        F: FnOnce() -> AppState + Send + 'static,
    {
        let shared = Arc::new(AppShared {
            name: String::from(app_id.process_name()),
            inbox: SpinLock::new(VecDeque::new()),
            outbox: SpinLock::new(VecDeque::new()),
            rion_requests: SpinLock::new(VecDeque::new()),
            surface: SpinLock::new(None),
            surface_seq: AtomicU64::new(0),
            snap: SpinLock::new(AppSnapshot::default()),
            alive: AtomicBool::new(true),
            beat: AtomicU64::new(timer::uptime_ms()),
            asked: AtomicU64::new(timer::uptime_ms()),
        });

        let sh = shared.clone();
        let tname = format!("app:{}#{}", app_id.process_name(), win_id);
        #[cfg(not(target_arch = "wasm32"))]
        let tid = thread::spawn(&tname, move || {
            run_app_thread(sh, unified_toolbar, w, h, fmt, initial_ctx, factory);
        })
        .unwrap_or(0);
        #[cfg(target_arch = "wasm32")]
        let tid = web_apps::add(&tname, AppRunner::new(sh, unified_toolbar, w, h, fmt, initial_ctx, factory));

        if tid == 0 {
            shared.alive.store(false, Ordering::Release);
        }

        Self {
            thread_id: tid,
            app_id,
            unified_toolbar,
            shared,
        }
    }

    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    pub fn send(&self, cmd: AppCmd) {
        if self.is_alive() {
            if matches!(cmd, AppCmd::MouseDown { .. } | AppCmd::Key { .. } | AppCmd::Scroll { .. }) {
                let _ = self.shared.asked.compare_exchange(0, timer::uptime_ms(), Ordering::Relaxed, Ordering::Relaxed);
            }
            self.shared.inbox.lock().push_back(cmd);
        }
    }

    pub fn drain_actions(&self) -> Vec<AppAction> {
        let mut q = self.shared.outbox.lock();
        q.drain(..).collect()
    }

    pub fn take_rion_request(&self) -> Option<String> {
        self.shared.rion_requests.lock().pop_front()
    }

    pub fn snapshot(&self) -> AppSnapshot {
        self.shared.snap.lock().clone()
    }

    pub fn surface_seq(&self) -> u64 {
        self.shared.surface_seq.load(Ordering::Acquire)
    }

    pub fn blit_to(&self, canvas: &mut Canvas, dst: Rect) -> bool {
        let surf = self.shared.surface.lock().clone();
        if let Some(s) = surf {
            if s.w == dst.w && s.h == dst.h {
                canvas.blit_pixels(dst.x, dst.y, s.w, s.h, &s.pixels);
            } else {
                canvas.blit_pixels_scaled_alpha(dst, s.w, s.h, &s.pixels, 255, 0);
            }
            true
        } else {
            false
        }
    }

    pub fn snapshot_pixels(&self) -> Option<(i32, i32, Vec<u32>)> {
        let surf = self.shared.surface.lock().clone()?;
        Some((surf.w, surf.h, surf.pixels.clone()))
    }

    pub fn select_at_sync(&self, lx: i32, ly: i32, w: i32, h: i32) {
        if !self.is_alive() {
            return;
        }
        let prev = self.shared.snap.lock().select_seq;
        self.send(AppCmd::ContextSelectAt { x: lx, y: ly, w, h });
        let deadline = timer::uptime_ms() + 45;
        while timer::uptime_ms() < deadline {
            if self.shared.snap.lock().select_seq != prev || !self.is_alive() {
                break;
            }
            thread::sleep_ms(4);
        }
    }

    /// The app has had input waiting for a while and its loop has not come round: it is
    /// stuck (busy or blocked), like "not responding" on other systems.
    pub fn is_hung(&self) -> bool {
        if !self.is_alive() || self.thread_id == 0 {
            return false;
        }
        let since = timer::uptime_ms().saturating_sub(self.shared.beat.load(Ordering::Acquire));
        since > 2500 && !self.shared.inbox.lock().is_empty()
    }

    /// Force quit: ends the app's thread without waiting for it to answer.
    pub fn force_quit(&self) {
        self.shutdown();
        #[cfg(not(target_arch = "wasm32"))]
        if self.thread_id != 0 {
            let _ = thread::kill(self.thread_id);
        }
    }

    pub fn shutdown(&self) {
        self.shared.inbox.lock().push_back(AppCmd::Shutdown);
        self.shared.alive.store(false, Ordering::Release);
    }
}

/// One open app: its state, its offscreen canvas and the loop that serves the compositor.
/// Normally it runs in its own kernel thread ([`run_app_thread`]); OrbytOS Web has no
/// threads, so there the idle loop calls [`AppRunner::step`] directly.
struct AppRunner {
    shared: Arc<AppShared>,
    unified_toolbar: bool,
    fmt: PixelFormat,
    ctx: AppContext,
    state: Option<AppState>,
    w: i32,
    h: i32,
    canvas: Option<Canvas>,
    minimized: bool,
    seq: u64,
    select_seq: u64,
    last_tick_ms: u64,
    last_hover: (i32, i32),
    need_render: bool,
    fast: bool,
    /// Size of the last image rendered.
    drawn: (usize, usize),
}

impl AppRunner {
    fn new<F>(
        shared: Arc<AppShared>,
        unified_toolbar: bool,
        init_w: i32,
        init_h: i32,
        fmt: PixelFormat,
        ctx: AppContext,
        factory: F,
    ) -> Self
    where
        F: FnOnce() -> AppState,
    {
        let w = init_w.max(1);
        let h = init_h.max(1);
        Self {
            shared,
            unified_toolbar,
            fmt,
            ctx,
            state: Some(factory()),
            w,
            h,
            canvas: Some(Canvas::new(w as usize, h as usize, fmt)),
            minimized: false,
            seq: 0,
            select_seq: 0,
            last_tick_ms: timer::uptime_ms(),
            last_hover: (0, 0),
            need_render: true,
            fast: false,
            drawn: (0, 0),
        }
    }

    /// Milliseconds to wait before the next step.
    fn sleep_ms(&self) -> u64 {
        // A Linux window's thread only passes the mouse and keys on: at once.
        if matches!(self.state, Some(AppState::LinuxWin(_))) {
            return 4;
        }
        if self.fast || crate::liquidkit::animating_here() { 12 } else { 20 }
    }

    /// Serves pending commands, ticks and renders once. Returns false when the app ends.
    #[allow(unused_mut, unused_assignments)]
    fn step(&mut self) -> bool {
        let shared = self.shared.clone();
        let unified_toolbar = self.unified_toolbar;
        let fmt = self.fmt;
        if !shared.alive.load(Ordering::Acquire) {
            return false;
        }
        let began = timer::uptime_ms();
        shared.beat.store(began, Ordering::Release);
        let (Some(mut state), Some(mut canvas)) = (self.state.take(), self.canvas.take()) else {
            return false; // re-entered while already stepping
        };
        let mut ctx = self.ctx;
        let mut w = self.w;
        let mut h = self.h;
        let mut minimized = self.minimized;
        let mut seq = self.seq;
        let mut select_seq = self.select_seq;
        let mut last_tick_ms = self.last_tick_ms;
        let mut last_hover = self.last_hover;
        let mut need_render = self.need_render;


        // Drain pending commands from the OS compositor.
        let cmds: Vec<AppCmd> = {
            let mut q = shared.inbox.lock();
            q.drain(..).collect()
        };

        let mut stop = false;
        for cmd in cmds {
            match cmd {
                AppCmd::Shutdown => {
                    stop = true;
                    break;
                }
                AppCmd::UpdateCtx(new_ctx) => {
                    if ctx.theme_mode != new_ctx.theme_mode
                        || ctx.accent != new_ctx.accent
                        || ctx.lang != new_ctx.lang
                        || ctx.cursor_blink_on != new_ctx.cursor_blink_on
                    {
                        need_render = true;
                    }
                    ctx = new_ctx;
                }
                AppCmd::SetMinimized(m) => {
                    minimized = m;
                    if !m {
                        need_render = true;
                    }
                }
                AppCmd::Resize { w: nw, h: nh } => {
                    let nw = nw.max(1);
                    let nh = nh.max(1);
                    if nw != w || nh != h {
                        w = nw;
                        h = nh;
                        canvas = Canvas::new(w as usize, h as usize, fmt);
                        need_render = true;
                    }
                }
                AppCmd::MouseDown { x, y, ctx: c } => {
                    ctx = c;
                    let r = Rect::new(0, 0, w, h);
                    let act = state.on_mouse_down(r, x, y, &ctx);
                    push_action(&shared, act);
                    need_render = true;
                }
                AppCmd::MouseDrag { x, y } => {
                    let r = Rect::new(0, 0, w, h);
                    if state.on_mouse_drag(r, x, y) {
                        need_render = true;
                    }
                }
                AppCmd::MouseUp => {
                    state.on_mouse_up();
                    need_render = true;
                }
                AppCmd::MouseHover { x, y } => {
                    last_hover = (x, y);
                    let changed = match &mut state {
                        AppState::Browser(b) => b.on_hover(x, y),
                        AppState::TranslateKit(t) => t.on_hover(x, y),
                        AppState::RionAi(r) => r.on_hover(x, y),
                        AppState::LinuxWin(l) => l.on_hover(x, y),
                        _ => false,
                    };
                    if changed {
                        need_render = true;
                    }
                }
                AppCmd::Key { key, ctx: c } => {
                    ctx = c;
                    let act = state.on_key(key, &ctx);
                    push_action(&shared, act);
                    need_render = true;
                }
                AppCmd::Scroll { x, y, delta, ctx: c } => {
                    ctx = c;
                    let r = Rect::new(0, 0, w, h);
                    state.on_scroll(r, x, y, delta, &ctx);
                    need_render = true;
                }
                AppCmd::SyncWindowInfo(info) => match &state {
                    AppState::OrpRunner(r) => r.set_window_info(info),
                    AppState::Craft(c) => c.set_window_info(info),
                    _ => {}
                },
                AppCmd::Refresh => {
                    match &mut state {
                        AppState::Explorer(e) => e.refresh(),
                        AppState::Dolphin(d) => d.refresh(),
                        _ => {}
                    }
                    need_render = true;
                }
                AppCmd::Copy => match &mut state {
                    AppState::Explorer(e) => e.copy_selected(false),
                    AppState::Notes(n) => n.copy_to_clipboard(),
                    AppState::PostIts(p) => p.copy_to_clipboard(),
                    AppState::Terminal(t) => t.copy_to_clipboard(),
                    AppState::Craft(c) => c.copy_to_clipboard(),
                    AppState::Browser(b) => b.copy_to_clipboard(),
                    _ => {}
                },
                AppCmd::Cut => {
                    match &mut state {
                        AppState::Explorer(e) => e.copy_selected(true),
                        AppState::Notes(n) => n.cut_to_clipboard(),
                        AppState::PostIts(p) => p.cut_to_clipboard(),
                        AppState::Craft(c) => c.cut_to_clipboard(),
                        AppState::Browser(b) => b.cut_to_clipboard(),
                        _ => {}
                    }
                    need_render = true;
                }
                AppCmd::Paste => {
                    match &mut state {
                        AppState::Explorer(e) => e.paste_from_clipboard(),
                        AppState::Notes(n) => n.paste_from_clipboard(),
                        AppState::PostIts(p) => p.paste_from_clipboard(),
                        AppState::Terminal(t) => t.paste_from_clipboard(),
                        AppState::Craft(c) => c.paste_from_clipboard(),
                        AppState::Browser(b) => b.paste_from_clipboard(),
                        _ => {}
                    }
                    need_render = true;
                }
                AppCmd::DropOnTrash => {
                    if state.drop_on_trash() {
                        need_render = true;
                    }
                }
                AppCmd::OpenSettingsTab(tab) => {
                    if let AppState::Settings(ref mut s) = state {
                        s.set_tab(tab);
                    } else {
                        state = AppState::Settings(SettingsApp::with_tab(tab));
                    }
                    need_render = true;
                }
                AppCmd::OpenNoteFile(path) => {
                    if let AppState::Notes(ref mut notes) = state {
                        notes.open_file(&path);
                        need_render = true;
                    }
                }
                AppCmd::OpenPhotoFile(path) => {
                    if let AppState::Photos(ref mut photos) = state {
                        photos.open_file(&path);
                        need_render = true;
                    }
                }
                AppCmd::OpenAudioFile(path) => {
                    if let AppState::Audiox(ref mut audiox) = state {
                        audiox.open_file(&path);
                        need_render = true;
                    }
                }
                AppCmd::OpenZipFile(path) => {
                    if let AppState::Zipper(ref mut z) = state {
                        z.open_file(&path);
                        need_render = true;
                    }
                }
                AppCmd::OpenPdfFile(path) => {
                    if let AppState::PdFer(ref mut pdfer) = state {
                        pdfer.open_file(&path);
                        need_render = true;
                    }
                }
                AppCmd::OpenExplorerDir(path) => {
                    if let AppState::Explorer(ref mut explorer) = state {
                        explorer.navigate_to(&path, true);
                        need_render = true;
                    }
                }
                AppCmd::OpenBrowserUrl(url) => {
                    if let AppState::Browser(ref mut browser) = state {
                        browser.open_url(&url, &ctx);
                        need_render = true;
                    }
                }
                AppCmd::DolphinDownload(url) => {
                    if let AppState::Dolphin(ref mut d) = state {
                        d.start_download(&url);
                        need_render = true;
                    }
                }
                AppCmd::CraftCreateProject { name, desc, code } => {
                    if let AppState::Craft(ref mut c) = state {
                        c.create_project_from_rion(&name, &desc, code.as_deref());
                        need_render = true;
                    }
                }
                AppCmd::ContextSelectAt { x, y, w: cw, h: ch } => {
                    if let AppState::Explorer(ref mut e) = state {
                        e.select_at(Rect::new(0, 0, cw, ch), x, y);
                        need_render = true;
                    }
                    select_seq = select_seq.wrapping_add(1);
                }
                AppCmd::ContextMenu(act, c) => {
                    ctx = c;
                    let out = dispatch_context_in_app(&mut state, act, &ctx);
                    push_action(&shared, out);
                    need_render = true;
                }
            }
        }
        if stop {
            return false;
        }

        // Periodic per-app tick (isolated inside this app's own thread).
        let now = timer::uptime_ms();
        let (mut ticked, mut drew) = (now, now);
        let fast = is_fast_app(&state, minimized);
        let tick_period = if fast { 35 } else { 150 };
        if now.saturating_sub(last_tick_ms) >= tick_period {
            last_tick_ms = now;
            if tick_app_state(&mut state, minimized) && !minimized {
                need_render = true;
            }
            ticked = timer::uptime_ms();
            drew = ticked;
        }

        // Its image does not come from here: one is made at first and when the size changes.
        if matches!(state, AppState::LinuxWin(_)) && (canvas.width, canvas.height) == self.drawn {
            need_render = false;
        }

        // A segmented control still sliding: keep drawing frames until it settles.
        if crate::liquidkit::animating_here() {
            need_render = true;
        }

        if let AppState::Craft(ref mut c) = state {
            if let Some(q) = c.take_rion_request() {
                shared.rion_requests.lock().push_back(q);
            }
        }

        if need_render && !minimized {
            let theme = Theme::from_settings(ctx.theme_mode, ctx.accent);
            let cr = Rect::new(0, 0, w, h);
            canvas.clear(if unified_toolbar { theme.window_bg } else { Color::TRANSPARENT });
            if unified_toolbar {
                if let AppState::Browser(ref b) = state {
                    b.render_safari(&mut canvas, cr, &theme, &ctx, last_hover.0, last_hover.1);
                } else if let AppState::Explorer(ref e) = state {
                    e.render_ui(&mut canvas, cr, &theme, last_hover.0, last_hover.1);
                } else {
                    state.render(&mut canvas, cr, &theme, &ctx);
                }
            } else {
                state.render(&mut canvas, cr, &theme, &ctx);
            }

            self.drawn = (canvas.width, canvas.height);
            seq = seq.wrapping_add(1);
            let surf = Arc::new(AppSurface {
                w,
                h,
                pixels: canvas.pixels.clone(),
                seq,
            });
            *shared.surface.lock() = Some(surf);
            shared.surface_seq.store(seq, Ordering::Release);
            need_render = false;
            drew = timer::uptime_ms();
            let asked = shared.asked.swap(0, Ordering::Relaxed);
            if asked != 0 && drew > asked + 120 {
                orbyt_kernel::slow(format_args!("la app tardó {} ms en contestar", drew - asked));
            }
        }
        if drew > began + 80 {
            orbyt_kernel::slow(format_args!(
                "{}: órdenes {} ms, tarea {} ms, dibujo {} ms ({}x{})",
                shared.name, now - began, ticked - now, drew - ticked, w, h
            ));
        }

        *shared.snap.lock() = collect_snapshot(&state, minimized, select_seq);
        self.state = Some(state);
        self.canvas = Some(canvas);
        self.ctx = ctx;
        self.w = w;
        self.h = h;
        self.minimized = minimized;
        self.seq = seq;
        self.select_seq = select_seq;
        self.last_tick_ms = last_tick_ms;
        self.last_hover = last_hover;
        self.need_render = need_render;
        self.fast = fast;
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_app_thread<F>(
    shared: Arc<AppShared>,
    unified_toolbar: bool,
    init_w: i32,
    init_h: i32,
    fmt: PixelFormat,
    ctx: AppContext,
    factory: F,
) where
    F: FnOnce() -> AppState,
{
    let mut runner = AppRunner::new(shared.clone(), unified_toolbar, init_w, init_h, fmt, ctx, factory);
    while runner.step() {
        thread::sleep_ms(runner.sleep_ms());
    }
    shared.alive.store(false, Ordering::Release);
}

/// OrbytOS Web: the open apps, stepped in turn whenever the system is idle (`hlt`).
#[cfg(target_arch = "wasm32")]
mod web_apps {
    use super::*;
    use core::cell::UnsafeCell;

    struct Slot {
        due_ms: u64,
        runner: AppRunner,
    }

    /// Only the browser worker's single thread touches this.
    struct Apps(UnsafeCell<Vec<alloc::boxed::Box<Slot>>>);
    unsafe impl Sync for Apps {}
    static APPS: Apps = Apps(UnsafeCell::new(Vec::new()));
    static NEXT_ID: AtomicU64 = AtomicU64::new(1000);
    static BUSY: AtomicBool = AtomicBool::new(false);

    pub fn add(_name: &str, runner: AppRunner) -> u32 {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) as u32;
        // Boxed: a slot must not move while its app is running (it may open another window).
        unsafe { (*APPS.0.get()).push(alloc::boxed::Box::new(Slot { due_ms: 0, runner })) };
        orbyt_kernel::web::set_idle_hook(step_all);
        id
    }

    /// Steps every app whose time has come. Re-entrant calls (an app that sleeps inside
    /// its own step) do nothing.
    fn step_all() {
        if BUSY.swap(true, Ordering::Acquire) {
            return;
        }
        let now = timer::uptime_ms();
        let mut i = 0;
        loop {
            // An app may open another window while it runs: index the list, do not iterate it.
            let slot: *mut Slot = unsafe {
                let v = &mut *APPS.0.get();
                if i >= v.len() {
                    break;
                }
                &mut *v[i]
            };
            let due = unsafe { (*slot).due_ms };
            if now >= due {
                let alive = unsafe { (*slot).runner.step() };
                let v = unsafe { &mut *APPS.0.get() };
                if !alive {
                    v[i].runner.shared.alive.store(false, Ordering::Release);
                    v.remove(i);
                    continue;
                }
                v[i].due_ms = now + v[i].runner.sleep_ms();
            }
            i += 1;
        }
        BUSY.store(false, Ordering::Release);
    }
}

fn push_action(shared: &Arc<AppShared>, act: AppAction) {
    if !matches!(act, AppAction::None) {
        shared.outbox.lock().push_back(act);
    }
}

fn is_fast_app(state: &AppState, minimized: bool) -> bool {
    if minimized {
        return matches!(state, AppState::Oreo(o) if o.is_running());
    }
    match state {
        AppState::Browser(b) => b.is_loading(),
        AppState::LookIn(l) => l.in_call(),
        AppState::Craft(c) => c.is_busy(),
        AppState::Terminal(t) => t.has_live_kit(),
        AppState::TranslateKit(t) => t.is_busy(),
        AppState::LinuxWin(_) => true,
        AppState::Oreo(o) => o.is_running() || o.is_animating(),
        AppState::PhoneMirror(_) => true,
        AppState::Camera(c) => c.is_live(),
        AppState::Photos(p) => p.is_playing_video(),
        AppState::Clock(c) => c.needs_fast_tick(),
        AppState::PdFer(p) => p.has_pending(),
        AppState::Zipper(z) => z.is_busy(),
        AppState::RionAi(r) => r.is_busy(),
        _ => false,
    }
}

fn tick_app_state(state: &mut AppState, minimized: bool) -> bool {
    match state {
        AppState::Monitor(m) => {
            m.tick_sample();
            !minimized
        }
        AppState::Clock(c) => {
            c.tick();
            !minimized && c.needs_fast_tick()
        }
        AppState::Photos(p) => !minimized && p.tick(),
        AppState::Explorer(e) => !minimized && e.poll_external(),
        AppState::Dolphin(d) => {
            d.refresh();
            false
        }
        AppState::Audiox(a) => !minimized && a.refresh_if_needed(),
        AppState::PdFer(p) => !minimized && p.has_pending(),
        AppState::Zipper(z) => z.tick() && !minimized,
        AppState::RionAi(r) => r.tick() && !minimized,
        AppState::Browser(b) => !minimized && b.tick(),
        AppState::LookIn(l) => !minimized && l.tick(),
        AppState::Craft(c) => !minimized && c.tick(),
        AppState::Terminal(t) => !minimized && t.tick(),
        AppState::TranslateKit(t) => t.tick() && !minimized,
        AppState::DolphinStore(s) => !minimized && s.tick(),
        AppState::Messages(m) => !minimized && m.tick(),
        AppState::OrbytDrop(a) => !minimized && a.tick(),
        AppState::Backup(a) => !minimized && a.tick(),
        AppState::Weather(a) => !minimized && a.tick(),
        AppState::Settings(s) => s.tick(),
        AppState::Oreo(o) => o.tick(),
        AppState::PhoneMirror(pm) => pm.tick() && !minimized,
        AppState::Camera(c) => c.tick() && !minimized,
        // The desktop shows its image straight from Soli (see `WindowManager::present_linux`).
        AppState::LinuxWin(_) => false,
        _ => false,
    }
}

fn collect_snapshot(state: &AppState, minimized: bool, select_seq: u64) -> AppSnapshot {
    let mut s = AppSnapshot {
        select_seq,
        ..AppSnapshot::default()
    };
    if !minimized {
        s.is_loading = match state {
            AppState::Browser(b) => b.is_loading(),
            AppState::LookIn(l) => l.in_call(),
            AppState::Craft(c) => c.is_busy(),
            AppState::Terminal(t) => t.has_live_kit(),
            AppState::TranslateKit(t) => t.is_busy(),
            AppState::LinuxWin(_) => true,
            AppState::Oreo(o) => o.is_running(),
            AppState::PhoneMirror(pm) => pm.is_active(),
            AppState::Camera(c) => c.is_live(),
            AppState::Photos(p) => p.is_playing_video(),
            _ => false,
        };
    }
    match state {
        AppState::Clock(c) => {
            s.clock_open = !minimized;
            s.clock_fast = !minimized && c.needs_fast_tick();
        }
        AppState::Oreo(o) => {
            s.oreo_animating = o.is_animating();
            s.oreo_running = o.is_running();
        }
        AppState::LinuxWin(l) => {
            s.linux_win_id = Some(l.win);
        }
        AppState::Explorer(e) => {
            s.has_selection = e.has_selection();
            s.in_system = e.in_system();
            s.can_rename = e.can_rename_selected();
            s.has_selected_image = e.selected_image_path().is_some();
            s.has_selected_file = e.selected_file_path().is_some();
            s.can_compress = e.selected_compressible().is_some();
            s.has_selected_zip = e.selected_zip().is_some();
            let (modal, hits) = e.toolbar_hit_rects();
            s.explorer_modal = modal;
            s.explorer_toolbar_hits = hits;
        }
        AppState::Browser(b) => {
            s.browser_can_back = b.ctx_can_back();
        }
        _ => {}
    }
    s
}

fn dispatch_context_in_app(state: &mut AppState, act: ContextAction, ctx: &AppContext) -> AppAction {
    match act {
        ContextAction::WindowCopy(_) => match state {
            AppState::Explorer(e) => e.copy_selected(false),
            AppState::Notes(n) => n.copy_to_clipboard(),
            AppState::PostIts(p) => p.copy_to_clipboard(),
            AppState::Terminal(t) => t.copy_to_clipboard(),
            AppState::Craft(c) => c.copy_to_clipboard(),
            AppState::Browser(b) => b.copy_to_clipboard(),
            _ => {}
        },
        ContextAction::WindowCut(_) => match state {
            AppState::Explorer(e) => e.copy_selected(true),
            AppState::Notes(n) => n.cut_to_clipboard(),
            AppState::PostIts(p) => p.cut_to_clipboard(),
            AppState::Craft(c) => c.cut_to_clipboard(),
            AppState::Browser(b) => b.cut_to_clipboard(),
            _ => {}
        },
        ContextAction::WindowPaste(_) => match state {
            AppState::Explorer(e) => e.paste_from_clipboard(),
            AppState::Notes(n) => n.paste_from_clipboard(),
            AppState::PostIts(p) => p.paste_from_clipboard(),
            AppState::Terminal(t) => t.paste_from_clipboard(),
            AppState::Craft(c) => c.paste_from_clipboard(),
            AppState::Browser(b) => b.paste_from_clipboard(),
            _ => {}
        },
        ContextAction::ExplorerOpen(_) => {
            if let AppState::Explorer(e) = state {
                return e.ctx_open_selected();
            }
        }
        ContextAction::ExplorerRename(_) => {
            if let AppState::Explorer(e) = state {
                e.ctx_rename_selected();
            }
        }
        ContextAction::ExplorerSetWallpaper(_) => {
            if let AppState::Explorer(e) = state {
                if let Some(p) = e.selected_image_path() {
                    return AppAction::SetWallpaperImage(p);
                }
            }
        }
        ContextAction::ExplorerShareDrop(_) => {
            if let AppState::Explorer(e) = state {
                if let Some(p) = e.selected_file_path() {
                    crate::apps::orbytdrop::set_pending_file(&p);
                    return AppAction::OpenApp(crate::apps::AppId::OrbytDrop);
                }
            }
        }
        ContextAction::ExplorerCompress(_) => {
            if let AppState::Explorer(e) = state {
                if let Some(p) = e.selected_compressible() {
                    crate::zipkit::start_compress(alloc::vec![p]);
                }
            }
        }
        ContextAction::ExplorerExtract(_) => {
            if let AppState::Explorer(e) = state {
                if let Some(p) = e.selected_zip() {
                    crate::zipkit::start_extract(p, String::new(), Vec::new());
                }
            }
        }
        ContextAction::ExplorerNewFolder(_) => {
            if let AppState::Explorer(e) = state {
                e.ctx_new_folder();
            }
        }
        ContextAction::ExplorerTrash(_) => {
            if let AppState::Explorer(e) = state {
                e.ctx_trash_selected();
            }
        }
        ContextAction::BrowserCopyUrl(_) => {
            if let AppState::Browser(b) = state {
                b.ctx_copy_url();
            }
        }
        ContextAction::BrowserPasteGo(_) => {
            if let AppState::Browser(b) = state {
                b.ctx_paste_and_go(ctx);
            }
        }
        ContextAction::BrowserReload(_) => {
            if let AppState::Browser(b) = state {
                b.ctx_reload(ctx);
            }
        }
        ContextAction::BrowserBack(_) => {
            if let AppState::Browser(b) = state {
                b.ctx_back(ctx);
            }
        }
        ContextAction::OpenInChromium(_) => {
            if let AppState::Browser(b) = state {
                b.ctx_open_in_chromium();
            }
        }
        ContextAction::BrowserEngines(_) => {
            if let AppState::Browser(b) = state {
                b.open_engine_settings();
            }
        }
        ContextAction::BrowserToggleJs(_) => {
            if let AppState::Browser(b) = state {
                b.ctx_toggle_js();
            }
        }
        _ => {}
    }
    AppAction::None
}
