use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect,
    fill_rounded_rect_vgradient, isqrt_u64, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{task, timer};

use crate::apps::settings::SettingsApp;
use crate::apps::{AppAction, AppContext, AppId, AppState};
use crate::dock::{Dock, DOCK_H};
use crate::menubar::MENUBAR_H;
use crate::theme::Theme;

pub const TITLEBAR_H: i32 = 32;
const WIN_RADIUS: i32 = 11;
const OPEN_ANIM_MS: u64 = 200;
const CLOSE_ANIM_MS: u64 = 175;
const GENIE_ANIM_MS: u64 = 240;

enum WinAnim {
    Open {
        win_id: u32,
        start_ms: u64,
        sw: i32,
        sh: i32,
        pixels: Vec<u32>,
    },
    Close {
        rect: Rect,
        start_ms: u64,
        sw: i32,
        sh: i32,
        pixels: Vec<u32>,
    },
    Minimize {
        rect: Rect,
        dock_cx: i32,
        dock_y: i32,
        start_ms: u64,
        sw: i32,
        sh: i32,
        pixels: Vec<u32>,
    },
    Restore {
        win_id: u32,
        rect: Rect,
        dock_cx: i32,
        dock_y: i32,
        start_ms: u64,
        sw: i32,
        sh: i32,
        pixels: Vec<u32>,
    },
}

pub struct Window {
    pub id: u32,
    pub pid: u32,
    pub app_id: AppId,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub min_w: i32,
    pub min_h: i32,
    pub minimized: bool,
    pub maximized: bool,
    pub saved_rect: Rect,
    pub state: AppState,
}

impl Window {
    pub fn has_unified_toolbar(&self) -> bool {
        matches!(self.app_id, AppId::Browser | AppId::Explorer)
    }

    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    pub fn content_rect(&self) -> Rect {
        if self.has_unified_toolbar() {
            self.rect()
        } else {
            Rect::new(self.x, self.y + TITLEBAR_H, self.w, (self.h - TITLEBAR_H).max(0))
        }
    }

    fn traffic_centers(&self) -> [(i32, i32); 3] {
        let cy = if self.has_unified_toolbar() {
            self.y + 24
        } else {
            self.y + TITLEBAR_H / 2
        };
        [(self.x + 18, cy), (self.x + 38, cy), (self.x + 58, cy)]
    }
}

pub const EDGE_L: u8 = 1;
pub const EDGE_R: u8 = 2;
pub const EDGE_T: u8 = 4;
pub const EDGE_B: u8 = 8;
/// How far outside a window its edges can be grabbed.
const GRAB_OUT: i32 = 6;
/// How far inside a window its edges can be grabbed (kept small so content stays clickable).
const GRAB_IN: i32 = 4;
/// Corner grab size (both inside and along the edge).
const GRAB_CORNER: i32 = 16;

/// Which resize edges of `r` are under (mx, my); 0 = none.
fn resize_edges(r: Rect, mx: i32, my: i32) -> u8 {
    let (l, t, rt, b) = (r.x, r.y, r.right(), r.bottom());
    if mx < l - GRAB_OUT || mx >= rt + GRAB_OUT || my < t - GRAB_OUT || my >= b + GRAB_OUT {
        return 0;
    }
    let near_l = mx < l + GRAB_IN;
    let near_r = mx >= rt - GRAB_IN;
    let near_t = my < t + GRAB_IN;
    let near_b = my >= b - GRAB_IN;
    let corner_l = mx < l + GRAB_CORNER;
    let corner_r = mx >= rt - GRAB_CORNER;
    let corner_t = my < t + GRAB_CORNER;
    let corner_b = my >= b - GRAB_CORNER;
    let mut e = 0;
    if near_l || (corner_l && (near_t || near_b)) {
        e |= EDGE_L;
    }
    if near_r || (corner_r && (near_t || near_b)) {
        e |= EDGE_R;
    }
    if near_t || (corner_t && (near_l || near_r)) {
        e |= EDGE_T;
    }
    if near_b || (corner_b && (near_l || near_r)) {
        e |= EDGE_B;
    }
    e
}

/// Cursor shape for a set of edges (see `cursor_overlay`): 0 arrow, 1 ↔, 2 ↕, 3 ⤡ (nw-se), 4 ⤢ (ne-sw).
pub fn cursor_for_edges(e: u8) -> u8 {
    let h = e & (EDGE_L | EDGE_R) != 0;
    let v = e & (EDGE_T | EDGE_B) != 0;
    match (h, v) {
        (true, true) => {
            if (e & EDGE_L != 0) == (e & EDGE_T != 0) {
                3
            } else {
                4
            }
        }
        (true, false) => 1,
        (false, true) => 2,
        _ => 0,
    }
}

enum DragMode {
    None,
    Move { win_id: u32, off_x: i32, off_y: i32 },
    /// `edges`: bit set of EDGE_* — which sides follow the mouse.
    Resize { win_id: u32, edges: u8, start_mx: i32, start_my: i32, orig: Rect },
    /// Mouse button held inside a window's content: drag events go to the app (text selection).
    Content { win_id: u32 },
}

pub struct WindowManager {
    pub windows: Vec<Window>,
    next_id: u32,
    drag: DragMode,
    last_tb_click_id: Option<u32>,
    last_tb_click_ms: u64,
    anims: Vec<WinAnim>,
    last_format: PixelFormat,
    last_ctx: Option<AppContext>,
    last_w: usize,
    last_h: usize,
}

impl WindowManager {
    pub fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_id: 1,
            drag: DragMode::None,
            last_tb_click_id: None,
            last_tb_click_ms: 0,
            anims: Vec::new(),
            last_format: PixelFormat::Bgrx,
            last_ctx: None,
            last_w: 1280,
            last_h: 800,
        }
    }

    pub fn is_animating(&self) -> bool {
        !self.anims.is_empty()
            || self.windows.iter().any(|w| {
                !w.minimized && matches!(&w.state, AppState::Oreo(o) if o.is_animating())
            })
    }

    pub fn tick_animations(&mut self) -> bool {
        if self.anims.is_empty() {
            return false;
        }
        let now = timer::uptime_ms();
        let mut to_unminimize = Vec::new();
        self.anims.retain(|a| match a {
            WinAnim::Open { start_ms, .. } => now.saturating_sub(*start_ms) < OPEN_ANIM_MS,
            WinAnim::Close { start_ms, .. } => now.saturating_sub(*start_ms) < CLOSE_ANIM_MS,
            WinAnim::Minimize { start_ms, .. } => now.saturating_sub(*start_ms) < GENIE_ANIM_MS,
            WinAnim::Restore { win_id, start_ms, .. } => {
                if now.saturating_sub(*start_ms) < GENIE_ANIM_MS {
                    true
                } else {
                    to_unminimize.push(*win_id);
                    false
                }
            }
        });
        for id in to_unminimize {
            if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                w.minimized = false;
            }
        }
        true
    }

    fn snapshot_win(win: &Window, format: PixelFormat, ctx: &AppContext) -> (i32, i32, Vec<u32>) {
        if win.w <= 0 || win.h <= 0 {
            return (0, 0, Vec::new());
        }
        let theme = Theme::from_settings(ctx.theme_mode, ctx.accent);
        let mut tmp = Canvas::new(win.w as usize, win.h as usize, format);
        let mut copy_win_r = win.rect();
        copy_win_r.x = 0;
        copy_win_r.y = 0;
        draw_window_body(&mut tmp, win, copy_win_r, true, &theme, ctx, -1, -1);
        stroke_rounded_rect(&mut tmp, 0, 0, win.w, win.h, WIN_RADIUS, theme.window_border);
        (win.w, win.h, tmp.pixels)
    }

    fn dock_point_for(&self, app: AppId) -> (i32, i32) {
        let running = self.running_apps();
        Dock::icon_center(self.last_w, self.last_h, app, &running)
    }

    pub fn open_app_at(
        &mut self,
        app_id: AppId,
        x: i32,
        y: i32,
        ctx: &AppContext,
    ) -> u32 {
        let (w, h) = app_id.default_size();
        let (min_w, min_h) = app_id.min_size();
        let pid = task::spawn_process(app_id.process_name(), app_id.mem_kb());
        let id = self.next_id;
        self.next_id += 1;

        self.windows.push(Window {
            id,
            pid,
            app_id,
            title: app_id.title_string(ctx.lang),
            x,
            y: y.max(MENUBAR_H + 6),
            w,
            h,
            min_w,
            min_h,
            minimized: false,
            maximized: false,
            saved_rect: Rect::new(x, y, w, h),
            state: AppState::new(app_id, ctx),
        });
        self.anims.push(WinAnim::Open {
            win_id: id,
            start_ms: timer::uptime_ms(),
            sw: 0,
            sh: 0,
            pixels: Vec::new(),
        });
        id
    }

    pub fn focus_or_open(&mut self, app_id: AppId, ctx: &AppContext) -> u32 {
        if let Some(idx) = self.windows.iter().rposition(|w| w.app_id == app_id) {
            let was_min = self.windows[idx].minimized;
            let mut win = self.windows.remove(idx);
            let id = win.id;
            if was_min {
                let (dock_cx, dock_y) = self.dock_point_for(win.app_id);
                let rect = win.rect();
                let (sw, sh, pixels) = Self::snapshot_win(&win, self.last_format, ctx);
                if !pixels.is_empty() {
                    win.minimized = true;
                    self.anims.push(WinAnim::Restore {
                        win_id: id,
                        rect,
                        dock_cx,
                        dock_y,
                        start_ms: timer::uptime_ms(),
                        sw,
                        sh,
                        pixels,
                    });
                } else {
                    win.minimized = false;
                }
            }
            self.windows.push(win);
            return id;
        }
        let (dw, dh) = app_id.default_size();
        let cascade = (self.windows.len() as i32 % 6) * 26;
        let min_x = 24;
        let max_x = (ctx.fb_width as i32 - dw - 24).max(min_x);
        let x = ((ctx.fb_width as i32 - dw) / 2 + cascade - 40).clamp(min_x, max_x);
        let min_y = MENUBAR_H + 8;
        let max_y = (ctx.fb_height as i32 - dh - DOCK_H - 8).max(min_y);
        let y = ((ctx.fb_height as i32 - dh - DOCK_H) / 2 + cascade - 16).clamp(min_y, max_y);
        self.open_app_at(app_id, x, y, ctx)
    }

    pub fn open_about(&mut self, ctx: &AppContext) {
        self.open_settings_tab(crate::apps::settings::SettingsTab::System, ctx);
    }

    pub fn open_settings_tab(&mut self, tab: crate::apps::settings::SettingsTab, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Settings, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Settings(ref mut s) = win.state {
                s.set_tab(tab);
            } else {
                win.state = AppState::Settings(SettingsApp::with_tab(tab));
            }
        }
    }

    pub fn open_note_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Notes, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Notes(ref mut notes) = win.state {
                notes.open_file(path);
            }
        }
    }

    pub fn open_photo_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Photos, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Photos(ref mut photos) = win.state {
                photos.open_file(path);
            }
        }
    }

    pub fn open_audio_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Audiox, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Audiox(ref mut audiox) = win.state {
                audiox.open_file(path);
            }
        }
    }

    pub fn open_explorer_dir(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Explorer, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Explorer(ref mut explorer) = win.state {
                explorer.navigate_to(path, true);
            }
        }
    }

    /// RionAI: start a Dolphin download of `url`.
    pub fn dolphin_download(&mut self, url: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Dolphin, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Dolphin(ref mut d) = win.state {
                d.start_download(url);
            }
        }
    }

    /// RionAI: new Craft project `name` with the OrbytScript RionAI generated.
    pub fn craft_create_project(&mut self, name: &str, desc: &str, code: Option<&str>, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Craft, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Craft(ref mut c) = win.state {
                c.create_project_from_rion(name, desc, code);
            }
        }
    }

    /// A prompt an app (Craft's AI tab) wants RionAI to handle.
    pub fn take_rion_request(&mut self) -> Option<String> {
        for w in self.windows.iter_mut() {
            if let AppState::Craft(ref mut c) = w.state {
                if let Some(q) = c.take_rion_request() {
                    return Some(q);
                }
            }
        }
        None
    }

    pub fn open_browser_url(&mut self, url: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Browser, ctx);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            if let AppState::Browser(ref mut browser) = win.state {
                browser.open_url(url, ctx);
            }
        }
    }

    pub fn open_orp_id(&mut self, app_id_str: &str, ctx: &AppContext) {
        if let Some(info) = crate::orp::find_by_id(app_id_str) {
            let _ = self.focus_or_open(AppId::Orp(info.slot), ctx);
        }
    }

    pub fn open_orp_file(&mut self, path: &str, ctx: &AppContext) {
        if let Ok((_, pkg, is_dolphin)) = crate::orp::install_orp_file(path) {
            orbyt_kernel::persist::mark_dirty();
            if is_dolphin {
                let _ = self.focus_or_open(AppId::Dolphin, ctx);
            } else if pkg.native && pkg.id == "craft" {
                let _ = self.focus_or_open(AppId::Craft, ctx);
            } else if let Some(info) = crate::orp::find_by_id(&pkg.id) {
                let _ = self.focus_or_open(AppId::Orp(info.slot), ctx);
            }
        }
    }

    pub fn preview_orp_file(&mut self, path: &str, ctx: &AppContext) {
        if let Ok(bytes) = orbyt_kernel::fs::read_file(path) {
            if let Ok(pkg) = crate::orp::decode_orp(&bytes) {
                let runner = crate::orp::OrpRunnerApp::from_package(&pkg, path);
                let title = alloc::format!("{} (Prueba)", pkg.name);
                let app_id = AppId::Orp(0);
                let (dw, dh) = app_id.default_size();
                let (min_w, min_h) = app_id.min_size();
                let pid = task::spawn_process("orp_preview", app_id.mem_kb());
                let id = self.next_id;
                self.next_id += 1;
                let min_x = 24;
                let max_x = (ctx.fb_width as i32 - dw - 24).max(min_x);
                let x = ((ctx.fb_width as i32 - dw) / 2 + 24).clamp(min_x, max_x);
                let min_y = MENUBAR_H + 8;
                let max_y = (ctx.fb_height as i32 - dh - DOCK_H - 8).max(min_y);
                let y = ((ctx.fb_height as i32 - dh - DOCK_H) / 2).clamp(min_y, max_y);
                self.windows.push(Window {
                    id,
                    pid,
                    app_id,
                    title,
                    x,
                    y,
                    w: dw,
                    h: dh,
                    min_w,
                    min_h,
                    minimized: false,
                    maximized: false,
                    saved_rect: Rect::new(x, y, dw, dh),
                    state: AppState::OrpRunner(runner),
                });
            }
        }
    }

    pub fn focused_window(&self) -> Option<&Window> {
        self.windows.iter().rev().find(|w| !w.minimized)
    }

    pub fn focused_window_mut(&mut self) -> Option<&mut Window> {
        self.windows.iter_mut().rev().find(|w| !w.minimized)
    }

    pub fn focused_app_title(&self) -> String {
        self.focused_window()
            .map(|w| w.app_id.title_string(crate::prefs::language()))
            .unwrap_or_else(|| String::from("OrbytOS"))
    }

    pub fn refresh_titles(&mut self, lang: crate::i18n::Language) {
        for w in &mut self.windows {
            w.title = w.app_id.title_string(lang);
        }
    }

    pub fn running_apps(&self) -> Vec<AppId> {
        let mut out = Vec::new();
        for w in &self.windows {
            if !out.contains(&w.app_id) {
                out.push(w.app_id);
            }
        }
        out
    }

    pub fn window_is_open(&self, id: AppId) -> bool {
        self.windows.iter().any(|w| w.app_id == id)
    }

    pub fn close_all_of(&mut self, id: AppId) {
        let ids: Vec<u32> = self.windows.iter().filter(|w| w.app_id == id).map(|w| w.id).collect();
        for wid in ids {
            self.close_window(wid);
        }
    }

    pub fn close_window(&mut self, win_id: u32) {
        if let Some(idx) = self.windows.iter().position(|w| w.id == win_id) {
            if !self.windows[idx].minimized {
                if let Some(ctx) = self.last_ctx {
                    let rect = self.windows[idx].rect();
                    let (sw, sh, pixels) = Self::snapshot_win(&self.windows[idx], self.last_format, &ctx);
                    if !pixels.is_empty() {
                        self.anims.push(WinAnim::Close {
                            rect,
                            start_ms: timer::uptime_ms(),
                            sw,
                            sh,
                            pixels,
                        });
                    }
                }
            }
            let pid = self.windows[idx].pid;
            self.windows.remove(idx);
            let _ = task::kill_process(pid);
        }
    }

    pub fn close_focused(&mut self) {
        if let Some(id) = self.focused_window().map(|w| w.id) {
            self.close_window(id);
        }
    }

    pub fn minimize_window(&mut self, win_id: u32) {
        let Some(idx) = self.windows.iter().position(|w| w.id == win_id) else {
            return;
        };
        if self.windows[idx].minimized {
            return;
        }
        let app_id = self.windows[idx].app_id;
        let rect = self.windows[idx].rect();
        if let Some(ctx) = self.last_ctx {
            let (dock_cx, dock_y) = self.dock_point_for(app_id);
            let (sw, sh, pixels) = Self::snapshot_win(&self.windows[idx], self.last_format, &ctx);
            if !pixels.is_empty() {
                self.anims.push(WinAnim::Minimize {
                    rect,
                    dock_cx,
                    dock_y,
                    start_ms: timer::uptime_ms(),
                    sw,
                    sh,
                    pixels,
                });
            }
        }
        self.windows[idx].minimized = true;
        self.sync_app_window_info();
    }

    pub fn minimize_focused(&mut self) {
        if let Some(id) = self.focused_window().map(|w| w.id) {
            self.minimize_window(id);
        }
    }

    pub fn toggle_maximize_id(&mut self, win_id: u32, screen_w: usize, screen_h: usize) {
        let Some(win) = self.windows.iter_mut().find(|w| w.id == win_id) else {
            return;
        };
        if win.maximized {
            win.x = win.saved_rect.x;
            win.y = win.saved_rect.y;
            win.w = win.saved_rect.w;
            win.h = win.saved_rect.h;
            win.maximized = false;
        } else {
            win.saved_rect = win.rect();
            win.x = 10;
            win.y = MENUBAR_H + 8;
            win.w = screen_w as i32 - 20;
            win.h = screen_h as i32 - MENUBAR_H - DOCK_H - 26;
            win.maximized = true;
        }
    }

    pub fn toggle_maximize_focused(&mut self, screen_w: usize, screen_h: usize) {
        if let Some(id) = self.focused_window().map(|w| w.id) {
            self.toggle_maximize_id(id, screen_w, screen_h);
        }
    }

    pub fn cycle_focus(&mut self) {
        let visible_indices: Vec<usize> = self
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.minimized)
            .map(|(i, _)| i)
            .collect();
        if visible_indices.len() >= 2 {
            let first_idx = visible_indices[0];
            let w = self.windows.remove(first_idx);
            self.windows.push(w);
        }
    }

    pub fn kill_by_pid(&mut self, pid: u32) {
        if let Some(idx) = self.windows.iter().position(|w| w.pid == pid) {
            self.windows.remove(idx);
        }
        let _ = task::kill_process(pid);
    }

    pub fn sync_app_window_info(&self) {
        let focused_id = self.focused_window().map(|w| w.id);
        for w in &self.windows {
            let cr = w.content_rect();
            let info = crate::orbytscript::AppWindowInfo {
                open: true,
                visible: !w.minimized,
                minimized: w.minimized,
                focused: Some(w.id) == focused_id && !w.minimized,
                maximized: w.maximized,
                width: cr.w,
                height: cr.h,
            };
            match &w.state {
                AppState::OrpRunner(r) => r.set_window_info(info),
                AppState::Craft(c) => c.set_window_info(info),
                _ => {}
            }
        }
    }

    pub fn tick_apps(&mut self) -> bool {
        self.sync_app_window_info();
        let mut changed = crate::apps::audiox::tick_global();
        for w in &mut self.windows {
            match &mut w.state {
                AppState::Monitor(m) => m.tick_sample(),
                AppState::Clock(c) => c.tick(),
                AppState::Explorer(e) => e.refresh(),
                AppState::Dolphin(d) => d.refresh(),
                AppState::Audiox(a) => {
                    if !w.minimized && a.refresh_if_needed() {
                        changed = true;
                    }
                }
                AppState::Browser(b) => {
                    if !w.minimized && b.tick() {
                        changed = true;
                    }
                }
                AppState::LookIn(l) => {
                    if !w.minimized && l.tick() {
                        changed = true;
                    }
                }
                AppState::Craft(c) => {
                    if !w.minimized && c.tick() {
                        changed = true;
                    }
                }
                AppState::Terminal(t) => {
                    if !w.minimized && t.tick() {
                        changed = true;
                    }
                }
                // OrbytAccount: la petición de red se lanza cuando "Conectando…" ya se ve.
                AppState::Settings(s) => {
                    if s.tick() {
                        changed = true;
                    }
                }
                // Una VM sigue funcionando aunque su ventana esté minimizada.
                AppState::Oreo(o) => {
                    if o.tick() {
                        changed = true;
                    }
                }
                AppState::PhoneMirror(pm) => {
                    if pm.tick() && !w.minimized {
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        changed
    }

    /// Atiende las ventanas de la Cámara (frames nuevos, cuenta atrás, flash…) en cada vuelta
    /// del bucle principal. `true` si alguna necesita redibujarse.
    pub fn tick_camera_apps(&mut self) -> bool {
        let mut changed = false;
        for w in &mut self.windows {
            if let AppState::Camera(c) = &mut w.state {
                if c.tick() && !w.minimized {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Returns true if any Phone Mirroring window is currently open.
    pub fn has_phone_mirror_open(&self) -> bool {
        self.windows.iter().any(|w| matches!(&w.state, AppState::PhoneMirror(_)))
    }

    /// Processes incoming bare-metal Phone Mirroring HTTP/UDP traffic and returns whether
    /// only the topmost phone screen rect needs a fast partial blit or a full redraw is needed.
    pub fn tick_phone_mirror_fast(&mut self) -> crate::apps::phone_mirror::MirrorTickResult {
        use crate::apps::phone_mirror::MirrorTickResult;
        let focused_id = self.focused_window().map(|w| w.id);
        let mut combined = MirrorTickResult::None;
        for w in &mut self.windows {
            if let AppState::PhoneMirror(pm) = &mut w.state {
                let res = pm.tick_detail();
                if !w.minimized {
                    match res {
                        MirrorTickResult::None => {}
                        MirrorTickResult::Full => combined = MirrorTickResult::Full,
                        MirrorTickResult::FrameOnly(sr) => {
                            if focused_id == Some(w.id) && combined != MirrorTickResult::Full {
                                combined = MirrorTickResult::FrameOnly(sr);
                            } else {
                                combined = MirrorTickResult::Full;
                            }
                        }
                    }
                }
            }
        }
        combined
    }

    /// Redraws only the phone screen contents inside the topmost Phone Mirroring window.
    pub fn render_topmost_phone_screen(&self, canvas: &mut Canvas, screen: Rect) -> bool {
        let Some(top) = self.focused_window() else {
            return false;
        };
        if top.minimized {
            return false;
        }
        let AppState::PhoneMirror(ref pm) = top.state else {
            return false;
        };
        let cr = top.content_rect();
        let clip = Rect::new(cr.x + 1, cr.y, (cr.w - 2).max(0), (cr.h - 2).max(0));
        if screen.x < clip.x
            || screen.y < clip.y
            || screen.right() > clip.right()
            || screen.bottom() > clip.bottom()
        {
            return false;
        }
        canvas.push_clip(clip);
        let ok = pm.render_screen_only(canvas, screen);
        canvas.pop_clip();
        ok
    }

    /// Processes incoming bare-metal Phone Mirroring HTTP/UDP requests cleanly.
    pub fn tick_phone_mirror(&mut self) -> bool {
        self.tick_phone_mirror_fast() != crate::apps::phone_mirror::MirrorTickResult::None
    }

    pub fn browser_loading(&self) -> bool {
        if crate::apps::audiox::is_playing() {
            return true;
        }
        self.windows.iter().any(|w| {
            !w.minimized
                && match &w.state {
                    AppState::Browser(b) => b.is_loading(),
                    AppState::LookIn(l) => l.in_call(),
                    AppState::Craft(c) => c.is_busy(),
                    AppState::Terminal(t) => t.has_live_kit(),
                    AppState::Oreo(o) => o.is_running(),
                    AppState::PhoneMirror(pm) => pm.is_active(),
                    AppState::Camera(c) => c.is_live(),
                    _ => false,
                }
        })
    }

    pub fn has_running_clock(&self) -> (bool, bool) {
        let mut any_open = false;
        let mut fast = false;
        for w in &self.windows {
            if !w.minimized {
                if let AppState::Clock(c) = &w.state {
                    any_open = true;
                    if c.needs_fast_tick() {
                        fast = true;
                    }
                }
            }
        }
        (any_open, fast)
    }

    pub fn render(&mut self, canvas: &mut Canvas, theme: &Theme, ctx: &AppContext, mx: i32, my: i32) {
        self.last_format = canvas.format;
        self.last_ctx = Some(*ctx);
        self.last_w = canvas.width;
        self.last_h = canvas.height;
        self.tick_animations();
        self.sync_app_window_info();

        let focused_id = self.focused_window().map(|w| w.id);
        let now = timer::uptime_ms();

        for anim in &mut self.anims {
            if let WinAnim::Open { win_id, sw, sh, pixels, .. } = anim {
                if pixels.is_empty() {
                    if let Some(win) = self.windows.iter().find(|w| w.id == *win_id) {
                        let (w0, h0, p0) = Self::snapshot_win(win, canvas.format, ctx);
                        *sw = w0;
                        *sh = h0;
                        *pixels = p0;
                    }
                }
            }
        }

        for win in &self.windows {
            if win.minimized {
                continue;
            }
            if self.anims.iter().any(|a| matches!(a, WinAnim::Open { win_id, pixels, .. } if *win_id == win.id && !pixels.is_empty())) {
                continue;
            }
            let is_focused = Some(win.id) == focused_id;
            let r = win.rect();

            draw_soft_shadow(
                canvas,
                r.x,
                r.y,
                r.w,
                r.h,
                WIN_RADIUS,
                if is_focused { 16 } else { 10 },
                if is_focused { 85 } else { 45 },
            );

            let unified = win.has_unified_toolbar();
            let mut tl_bg = [0u32; (WIN_RADIUS * WIN_RADIUS) as usize];
            let mut tr_bg = [0u32; (WIN_RADIUS * WIN_RADIUS) as usize];
            let mut bl_bg = [0u32; (WIN_RADIUS * WIN_RADIUS) as usize];
            let mut br_bg = [0u32; (WIN_RADIUS * WIN_RADIUS) as usize];
            if unified {
                snapshot_patch(canvas, r.x, r.y, WIN_RADIUS, &mut tl_bg);
                snapshot_patch(canvas, r.right() - WIN_RADIUS, r.y, WIN_RADIUS, &mut tr_bg);
            }
            snapshot_patch(canvas, r.x, r.bottom() - WIN_RADIUS, WIN_RADIUS, &mut bl_bg);
            snapshot_patch(canvas, r.right() - WIN_RADIUS, r.bottom() - WIN_RADIUS, WIN_RADIUS, &mut br_bg);

            draw_window_body(canvas, win, r, is_focused, theme, ctx, mx, my);

            if unified {
                restore_rounded_corner(
                    canvas,
                    r.x,
                    r.y,
                    (r.x + WIN_RADIUS) * 16,
                    (r.y + WIN_RADIUS) * 16,
                    WIN_RADIUS,
                    &tl_bg,
                );
                restore_rounded_corner(
                    canvas,
                    r.right() - WIN_RADIUS,
                    r.y,
                    (r.right() - WIN_RADIUS) * 16,
                    (r.y + WIN_RADIUS) * 16,
                    WIN_RADIUS,
                    &tr_bg,
                );
            }
            restore_rounded_corner(
                canvas,
                r.x,
                r.bottom() - WIN_RADIUS,
                (r.x + WIN_RADIUS) * 16,
                (r.bottom() - WIN_RADIUS) * 16,
                WIN_RADIUS,
                &bl_bg,
            );
            restore_rounded_corner(
                canvas,
                r.right() - WIN_RADIUS,
                r.bottom() - WIN_RADIUS,
                (r.right() - WIN_RADIUS) * 16,
                (r.bottom() - WIN_RADIUS) * 16,
                WIN_RADIUS,
                &br_bg,
            );

            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, WIN_RADIUS, theme.window_border);
        }

        for anim in &self.anims {
            match anim {
                WinAnim::Open { win_id, start_ms, sw, sh, pixels } if !pixels.is_empty() => {
                    let Some(win) = self.windows.iter().find(|w| w.id == *win_id) else {
                        continue;
                    };
                    let t_256 = (((now.saturating_sub(*start_ms).min(OPEN_ANIM_MS)) * 256) / OPEN_ANIM_MS) as u32;
                    let inv = 256 - t_256;
                    let ease = 256 - ((inv * inv * inv) >> 16);
                    let scale_256 = if t_256 < 185 {
                        220 + ((t_256 * 39) / 185) as i32
                    } else {
                        259 - (((t_256 - 185) * 3) / 71) as i32
                    };
                    let base = win.rect();
                    let dw = ((base.w * scale_256) >> 8).max(40);
                    let dh = ((base.h * scale_256) >> 8).max(40);
                    let dst = Rect::new(base.x + (base.w - dw) / 2, base.y + (base.h - dh) / 2, dw, dh);
                    let alpha = (70 + ((ease * 185) >> 8)).min(255) as u8;
                    draw_soft_shadow(canvas, dst.x, dst.y, dst.w, dst.h, WIN_RADIUS, 16, (alpha as u16 * 80 / 255) as u8);
                    canvas.blit_pixels_scaled_alpha(dst, *sw, *sh, pixels, alpha, WIN_RADIUS);
                }
                WinAnim::Close { rect, start_ms, sw, sh, pixels } => {
                    let t_256 = (((now.saturating_sub(*start_ms).min(CLOSE_ANIM_MS)) * 256) / CLOSE_ANIM_MS) as u32;
                    let inv = 256 - t_256;
                    let ease = 256 - ((inv * inv) >> 8);
                    let scale_256 = (256 - ((ease * 38) >> 8) as i32).max(200);
                    let dw = ((rect.w * scale_256) >> 8).max(40);
                    let dh = ((rect.h * scale_256) >> 8).max(40);
                    let dst = Rect::new(rect.x + (rect.w - dw) / 2, rect.y + (rect.h - dh) / 2, dw, dh);
                    let alpha = (255u32.saturating_sub(ease)).min(255) as u8;
                    canvas.blit_pixels_scaled_alpha(dst, *sw, *sh, pixels, alpha, WIN_RADIUS);
                }
                _ => {}
            }
        }
    }

    pub fn render_overlay_anims(&self, canvas: &mut Canvas) {
        let now = timer::uptime_ms();
        for anim in &self.anims {
            match anim {
                WinAnim::Minimize { rect, dock_cx, dock_y, start_ms, sw, sh, pixels } => {
                    let t_256 = (((now.saturating_sub(*start_ms).min(GENIE_ANIM_MS)) * 256) / GENIE_ANIM_MS) as u32;
                    canvas.blit_pixels_genie(*rect, *dock_cx, *dock_y, *sw, *sh, pixels, t_256);
                }
                WinAnim::Restore { rect, dock_cx, dock_y, start_ms, sw, sh, pixels, .. } => {
                    let elapsed = (((now.saturating_sub(*start_ms).min(GENIE_ANIM_MS)) * 256) / GENIE_ANIM_MS) as u32;
                    let t_256 = 256u32.saturating_sub(elapsed);
                    canvas.blit_pixels_genie(*rect, *dock_cx, *dock_y, *sw, *sh, pixels, t_256);
                }
                _ => {}
            }
        }
    }

    pub fn on_mouse_down(
        &mut self,
        mx: i32,
        my: i32,
        ctx: &AppContext,
    ) -> (bool, AppAction) {
        let mut hit_idx = None;
        for i in (0..self.windows.len()).rev() {
            let w = &self.windows[i];
            if w.minimized {
                continue;
            }
            if w.rect().contains(mx, my) || (!w.maximized && resize_edges(w.rect(), mx, my) != 0) {
                hit_idx = Some(i);
                break;
            }
        }
        let Some(idx) = hit_idx else {
            return (false, AppAction::None);
        };

        // Raise window to top of Z-order
        let win = self.windows.remove(idx);
        self.windows.push(win);
        let top_idx = self.windows.len() - 1;
        let win_id = self.windows[top_idx].id;
        self.sync_app_window_info();

        // Traffic lights hit test
        let centers = self.windows[top_idx].traffic_centers();
        for (i, &(cx, cy)) in centers.iter().enumerate() {
            let dx = mx - cx;
            let dy = my - cy;
            if dx * dx + dy * dy <= 64 {
                match i {
                    0 => self.close_window(win_id),
                    1 => self.minimize_window(win_id),
                    _ => self.toggle_maximize_id(win_id, ctx.fb_width, ctx.fb_height),
                }
                return (true, AppAction::None);
            }
        }

        let r = self.windows[top_idx].rect();

        // Resize from any edge or corner (not while maximized).
        let edges = if self.windows[top_idx].maximized { 0 } else { resize_edges(r, mx, my) };
        if edges != 0 {
            self.drag = DragMode::Resize { win_id, edges, start_mx: mx, start_my: my, orig: r };
            return (true, AppAction::None);
        }

        let is_drag = if self.windows[top_idx].has_unified_toolbar() {
            match &self.windows[top_idx].state {
                AppState::Browser(b) => b.is_drag_region(r, mx, my),
                AppState::Explorer(e) => e.is_drag_region(r, mx, my),
                _ => false,
            }
        } else {
            my >= r.y && my < r.y + TITLEBAR_H
        };

        // Titlebar drag / double-click maximize
        if is_drag {
            let now = timer::uptime_ms();
            if self.last_tb_click_id == Some(win_id) && now.saturating_sub(self.last_tb_click_ms) < 450 {
                self.last_tb_click_id = None;
                self.toggle_maximize_id(win_id, ctx.fb_width, ctx.fb_height);
                return (true, AppAction::None);
            }
            self.last_tb_click_id = Some(win_id);
            self.last_tb_click_ms = now;
            self.drag = DragMode::Move {
                win_id,
                off_x: mx - r.x,
                off_y: my - r.y,
            };
            return (true, AppAction::None);
        }

        let cr = self.windows[top_idx].content_rect();
        let act = self.windows[top_idx].state.on_mouse_down(cr, mx, my, ctx);
        self.drag = DragMode::Content { win_id };
        (true, act)
    }

    pub fn on_mouse_move(&mut self, mx: i32, my: i32, screen_w: usize, screen_h: usize) -> bool {
        match self.drag {
            DragMode::None => false,
            DragMode::Move { win_id, off_x, off_y } => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                    w.maximized = false;
                    w.x = (mx - off_x).clamp(-w.w + 80, screen_w as i32 - 80);
                    w.y = (my - off_y).clamp(MENUBAR_H, screen_h as i32 - 48);
                }
                true
            }
            DragMode::Resize { win_id, edges, start_mx, start_my, orig } => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                    w.maximized = false;
                    let (dx, dy) = (mx - start_mx, my - start_my);
                    let (sw, sh) = (screen_w as i32, screen_h as i32);
                    let (min_w, min_h) = (w.min_w.max(160), w.min_h.max(100));
                    if edges & EDGE_R != 0 {
                        w.w = (orig.w + dx).max(min_w).min(sw - w.x);
                    }
                    if edges & EDGE_B != 0 {
                        w.h = (orig.h + dy).max(min_h).min(sh - w.y - 12);
                    }
                    if edges & EDGE_L != 0 {
                        let right = orig.right();
                        let nx = (orig.x + dx).max(-right + 80).min(right - min_w);
                        w.x = nx;
                        w.w = right - nx;
                    }
                    if edges & EDGE_T != 0 {
                        let bottom = orig.bottom();
                        let ny = (orig.y + dy).max(MENUBAR_H).min(bottom - min_h);
                        w.y = ny;
                        w.h = bottom - ny;
                    }
                }
                true
            }
            DragMode::Content { win_id } => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                    let cr = w.content_rect();
                    w.state.on_mouse_drag(cr, mx, my)
                } else {
                    false
                }
            }
        }
    }

    /// Cursor shape for the pointer at (mx, my): resize arrows over window edges.
    pub fn cursor_kind(&self, mx: i32, my: i32) -> u8 {
        if let DragMode::Resize { edges, .. } = self.drag {
            return cursor_for_edges(edges);
        }
        if !matches!(self.drag, DragMode::None) {
            return 0;
        }
        for w in self.windows.iter().rev() {
            if w.minimized {
                continue;
            }
            let r = w.rect();
            let e = if w.maximized { 0 } else { resize_edges(r, mx, my) };
            if e != 0 {
                return cursor_for_edges(e);
            }
            if r.contains(mx, my) {
                return 0;
            }
        }
        0
    }

    pub fn on_mouse_up(&mut self) {
        if let DragMode::Content { win_id } = self.drag {
            if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                w.state.on_mouse_up();
            }
        }
        self.drag = DragMode::None;
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &AppContext) -> AppAction {
        if key.pressed {
            if key.alt && key.code == KeyCode::Tab {
                self.cycle_focus();
                return AppAction::None;
            }
            if key.ctrl && matches!(key.code, KeyCode::Char('w') | KeyCode::Char('W') | KeyCode::Char('q') | KeyCode::Char('Q')) {
                self.close_focused();
                return AppAction::None;
            }
        }
        if let Some(win) = self.focused_window_mut() {
            return win.state.on_key(key, ctx);
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, mx: i32, my: i32, delta: i32, ctx: &AppContext) {
        if delta == 0 {
            return;
        }
        for win in self.windows.iter_mut().rev() {
            if !win.minimized && win.rect().contains(mx, my) {
                let cr = win.content_rect();
                win.state.on_scroll(cr, mx, my, delta, ctx);
                return;
            }
        }
        if let Some(win) = self.focused_window_mut() {
            let cr = win.content_rect();
            win.state.on_scroll(cr, mx, my, delta, ctx);
        }
    }

    pub fn build_context_menu(
        &mut self,
        mx: i32,
        my: i32,
        lang: crate::i18n::Language,
    ) -> Option<Vec<crate::context_menu::ContextItem>> {
        use crate::context_menu::{ContextAction, ContextItem};
        use crate::i18n::tr;

        let idx = (0..self.windows.len())
            .rev()
            .find(|&i| !self.windows[i].minimized && self.windows[i].rect().contains(mx, my))?;
        let win = self.windows.remove(idx);
        self.windows.push(win);
        let top = self.windows.last_mut()?;
        let id = top.id;
        let cr = top.content_rect();

        let mut items = Vec::new();
        match &mut top.state {
            AppState::Explorer(e) => {
                e.select_at(cr, mx, my);
                let in_sys = e.in_system();
                if e.has_selection() {
                    items.push(ContextItem::new(tr(lang, "Abrir", "Open", "Obre"), ContextAction::ExplorerOpen(id)));
                    if e.selected_image_path().is_some() {
                        items.push(ContextItem::new(tr(lang, "Usar como fondo de pantalla", "Set as Wallpaper", "Fes-la servir de fons"), ContextAction::ExplorerSetWallpaper(id)));
                    }
                    items.push(ContextItem::new(tr(lang, "Copiar", "Copy", "Copia"), ContextAction::WindowCopy(id)).shortcut("Ctrl+C"));
                    items.push(
                        ContextItem::new(tr(lang, "Cortar", "Cut", "Retalla"), ContextAction::WindowCut(id))
                            .shortcut("Ctrl+X")
                            .enabled(!in_sys),
                    );
                    items.push(
                        ContextItem::new(tr(lang, "Mover a Papelera", "Move to Trash", "Envia a la Paperera"), ContextAction::ExplorerTrash(id))
                            .enabled(!in_sys)
                            .danger()
                            .sep(),
                    );
                }
                items.push(
                    ContextItem::new(tr(lang, "Pegar", "Paste", "Enganxa"), ContextAction::WindowPaste(id))
                        .shortcut("Ctrl+V")
                        .enabled(crate::clipboard::has_file() && !in_sys),
                );
                items.push(
                    ContextItem::new(tr(lang, "Nueva carpeta", "New Folder", "Nova carpeta"), ContextAction::ExplorerNewFolder(id))
                        .enabled(!in_sys)
                        .sep(),
                );
                items.push(ContextItem::new(tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), ContextAction::CloseWindow(id)));
            }
            AppState::Browser(b) => {
                items.push(ContextItem::new(tr(lang, "Atrás", "Back", "Enrere"), ContextAction::BrowserBack(id)).enabled(b.ctx_can_back()));
                items.push(ContextItem::new(tr(lang, "Recargar", "Reload", "Recarrega"), ContextAction::BrowserReload(id)).shortcut("Ctrl+R").sep());
                items.push(ContextItem::new(tr(lang, "Copiar URL", "Copy URL", "Copia URL"), ContextAction::BrowserCopyUrl(id)).shortcut("Ctrl+C"));
                items.push(
                    ContextItem::new(tr(lang, "Pegar e ir", "Paste and Go", "Enganxa i ves"), ContextAction::BrowserPasteGo(id))
                        .shortcut("Ctrl+V")
                        .enabled(crate::clipboard::has_text())
                        .sep(),
                );
                items.push(ContextItem::new(tr(lang, "Consola JavaScript", "JavaScript Console", "Consola JavaScript"), ContextAction::BrowserToggleJs(id)));
                items.push(ContextItem::new(tr(lang, "Motores de Orbit…", "Orbit Engines…", "Motors d'Orbit…"), ContextAction::BrowserEngines(id)).sep());
                items.push(ContextItem::new(tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), ContextAction::CloseWindow(id)));
            }
            AppState::Notes(_) | AppState::Craft(_) | AppState::PostIts(_) => {
                items.push(ContextItem::new(tr(lang, "Copiar", "Copy", "Copia"), ContextAction::WindowCopy(id)).shortcut("Ctrl+C"));
                items.push(ContextItem::new(tr(lang, "Cortar", "Cut", "Retalla"), ContextAction::WindowCut(id)).shortcut("Ctrl+X"));
                items.push(
                    ContextItem::new(tr(lang, "Pegar", "Paste", "Enganxa"), ContextAction::WindowPaste(id))
                        .shortcut("Ctrl+V")
                        .enabled(crate::clipboard::has_text())
                        .sep(),
                );
                items.push(ContextItem::new(tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), ContextAction::CloseWindow(id)));
            }
            AppState::Terminal(_) => {
                items.push(ContextItem::new(tr(lang, "Copiar línea", "Copy Line", "Copia línia"), ContextAction::WindowCopy(id)).shortcut("Ctrl+C"));
                items.push(
                    ContextItem::new(tr(lang, "Pegar", "Paste", "Enganxa"), ContextAction::WindowPaste(id))
                        .shortcut("Ctrl+V")
                        .enabled(crate::clipboard::has_text())
                        .sep(),
                );
                items.push(ContextItem::new(tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), ContextAction::CloseWindow(id)));
            }
            _ => {
                items.push(ContextItem::new(tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), ContextAction::CloseWindow(id)));
            }
        }
        Some(items)
    }

    pub fn dispatch_context_action(
        &mut self,
        act: crate::context_menu::ContextAction,
        ctx: &AppContext,
    ) -> AppAction {
        use crate::context_menu::ContextAction;
        match act {
            ContextAction::WindowCopy(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    match &mut w.state {
                        AppState::Explorer(e) => e.copy_selected(false),
                        AppState::Notes(n) => n.copy_to_clipboard(),
                        AppState::PostIts(p) => p.copy_to_clipboard(),
                        AppState::Terminal(t) => t.copy_to_clipboard(),
                        AppState::Craft(c) => c.copy_to_clipboard(),
                        AppState::Browser(b) => b.copy_to_clipboard(),
                        _ => {}
                    }
                }
                AppAction::None
            }
            ContextAction::WindowCut(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    match &mut w.state {
                        AppState::Explorer(e) => e.copy_selected(true),
                        AppState::Notes(n) => n.cut_to_clipboard(),
                        AppState::PostIts(p) => p.cut_to_clipboard(),
                        AppState::Craft(c) => c.cut_to_clipboard(),
                        AppState::Browser(b) => b.cut_to_clipboard(),
                        _ => {}
                    }
                }
                AppAction::None
            }
            ContextAction::WindowPaste(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    match &mut w.state {
                        AppState::Explorer(e) => e.paste_from_clipboard(),
                        AppState::Notes(n) => n.paste_from_clipboard(),
                        AppState::PostIts(p) => p.paste_from_clipboard(),
                        AppState::Terminal(t) => t.paste_from_clipboard(),
                        AppState::Craft(c) => c.paste_from_clipboard(),
                        AppState::Browser(b) => b.paste_from_clipboard(),
                        _ => {}
                    }
                }
                AppAction::None
            }
            ContextAction::ExplorerOpen(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Explorer(ref mut e) = w.state {
                        return e.ctx_open_selected();
                    }
                }
                AppAction::None
            }
            ContextAction::ExplorerSetWallpaper(wid) => {
                if let Some(w) = self.windows.iter().find(|w| w.id == wid) {
                    if let AppState::Explorer(ref e) = w.state {
                        if let Some(p) = e.selected_image_path() {
                            return AppAction::SetWallpaperImage(p);
                        }
                    }
                }
                AppAction::None
            }
            ContextAction::ExplorerNewFolder(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Explorer(ref mut e) = w.state {
                        e.ctx_new_folder();
                    }
                }
                AppAction::None
            }
            ContextAction::ExplorerTrash(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Explorer(ref mut e) = w.state {
                        e.ctx_trash_selected();
                    }
                }
                AppAction::None
            }
            ContextAction::BrowserCopyUrl(wid) => {
                if let Some(w) = self.windows.iter().find(|w| w.id == wid) {
                    if let AppState::Browser(ref b) = w.state {
                        b.ctx_copy_url();
                    }
                }
                AppAction::None
            }
            ContextAction::BrowserPasteGo(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Browser(ref mut b) = w.state {
                        b.ctx_paste_and_go(ctx);
                    }
                }
                AppAction::None
            }
            ContextAction::BrowserReload(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Browser(ref mut b) = w.state {
                        b.ctx_reload(ctx);
                    }
                }
                AppAction::None
            }
            ContextAction::BrowserBack(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Browser(ref mut b) = w.state {
                        b.ctx_back(ctx);
                    }
                }
                AppAction::None
            }
            ContextAction::BrowserEngines(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Browser(ref mut b) = w.state {
                        b.open_engine_settings();
                    }
                }
                AppAction::None
            }
            ContextAction::BrowserToggleJs(wid) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == wid) {
                    if let AppState::Browser(ref mut b) = w.state {
                        b.ctx_toggle_js();
                    }
                }
                AppAction::None
            }
            ContextAction::CloseWindow(wid) => {
                self.close_window(wid);
                AppAction::None
            }
            _ => AppAction::None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_window_body(
    canvas: &mut Canvas,
    win: &Window,
    r: Rect,
    is_focused: bool,
    theme: &Theme,
    ctx: &AppContext,
    mx: i32,
    my: i32,
) {
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, WIN_RADIUS, theme.window_bg);

    let unified = win.has_unified_toolbar();
    if unified {
        let cr = Rect::new(r.x, r.y, r.w, r.h);
        canvas.push_clip(Rect::new(cr.x + 1, cr.y + 1, (cr.w - 2).max(0), (cr.h - 2).max(0)));
        if let AppState::Browser(ref b) = win.state {
            b.render_safari(canvas, cr, theme, ctx, mx, my);
        } else if let AppState::Explorer(ref e) = win.state {
            e.render_ui(canvas, cr, theme, mx, my);
        } else {
            win.state.render(canvas, cr, theme, ctx);
        }
        canvas.pop_clip();
    } else {
        canvas.push_clip(Rect::new(r.x, r.y, r.w, TITLEBAR_H));
        fill_rounded_rect_vgradient(
            canvas,
            r.x,
            r.y,
            r.w,
            r.h,
            WIN_RADIUS,
            theme.titlebar_top,
            theme.titlebar_bot,
        );
        canvas.pop_clip();
        canvas.fill_rect(r.x + 1, r.y + TITLEBAR_H - 1, r.w - 2, 1, theme.divider);
    }

    let cy = if unified { r.y + 24 } else { r.y + TITLEBAR_H / 2 };
    let centers = [(r.x + 18, cy), (r.x + 38, cy), (r.x + 58, cy)];
    let hover_top = if unified { r.y + 8 } else { r.y + 4 };
    let hover_bot = if unified { r.y + 40 } else { r.y + TITLEBAR_H - 4 };
    let cluster_hovered =
        mx >= r.x + 8 && mx <= r.x + 68 && my >= hover_top && my <= hover_bot;
    let colors = if is_focused || cluster_hovered {
        [theme.traffic_close, theme.traffic_min, theme.traffic_max]
    } else {
        [theme.traffic_inactive, theme.traffic_inactive, theme.traffic_inactive]
    };

    for (i, &(cx, cy)) in centers.iter().enumerate() {
        fill_circle_aa(canvas, cx, cy, 6, colors[i]);
        if cluster_hovered {
            let glyph_c = Color::rgba(40, 18, 18, 195);
            match i {
                0 => {
                    draw_line_aa(canvas, cx - 2, cy - 2, cx + 2, cy + 2, 16, glyph_c);
                    draw_line_aa(canvas, cx - 2, cy + 2, cx + 2, cy - 2, 16, glyph_c);
                }
                1 => {
                    canvas.fill_rect(cx - 3, cy, 7, 1, glyph_c);
                }
                _ => {
                    canvas.fill_rect(cx - 3, cy, 7, 1, glyph_c);
                    canvas.fill_rect(cx, cy - 3, 1, 7, glyph_c);
                }
            }
        }
    }

    if !unified {
        let (tw, _) = measure_text(&win.title, FontStyle::Ui14Bold);
        let title_x = (r.x + (r.w - tw) / 2).max(r.x + 76);
        draw_text_clipped(
            canvas,
            title_x,
            r.y + 8,
            (r.w - 92).max(20),
            &win.title,
            FontStyle::Ui14Bold,
            if is_focused {
                theme.text_primary
            } else {
                theme.text_secondary
            },
        );

        let cr = Rect::new(r.x, r.y + TITLEBAR_H, r.w, (r.h - TITLEBAR_H).max(0));
        canvas.push_clip(Rect::new(cr.x + 1, cr.y, (cr.w - 2).max(0), (cr.h - 2).max(0)));
        win.state.render(canvas, cr, theme, ctx);
        canvas.pop_clip();
    }

    let gx = r.right() - 10;
    let gy = r.bottom() - 10;
    draw_line_aa(canvas, gx, gy + 5, gx + 5, gy, 14, theme.text_muted.with_alpha(95));
    draw_line_aa(canvas, gx + 3, gy + 5, gx + 5, gy + 3, 14, theme.text_muted.with_alpha(95));
}

fn snapshot_patch(canvas: &Canvas, x0: i32, y0: i32, size: i32, out: &mut [u32]) {
    for dy in 0..size {
        let py = y0 + dy;
        if py < 0 || py as usize >= canvas.height {
            continue;
        }
        for dx in 0..size {
            let px = x0 + dx;
            if px < 0 || px as usize >= canvas.width {
                continue;
            }
            out[(dy * size + dx) as usize] = canvas.pixels[py as usize * canvas.width + px as usize];
        }
    }
}

fn restore_rounded_corner(
    canvas: &mut Canvas,
    x0: i32,
    y0: i32,
    cx16: i32,
    cy16: i32,
    radius: i32,
    bg: &[u32],
) {
    let r16 = (radius as i64) * 16;
    for dy in 0..radius {
        let py = y0 + dy;
        if py < 0 || py as usize >= canvas.height {
            continue;
        }
        let d_y = (py * 16 + 8 - cy16) as i64;
        for dx in 0..radius {
            let px = x0 + dx;
            if px < 0 || px as usize >= canvas.width {
                continue;
            }
            let d_x = (px * 16 + 8 - cx16) as i64;
            let dist = isqrt_u64((d_x * d_x + d_y * d_y) as u64) as i64;
            let sd = dist - r16;
            if sd >= 8 {
                canvas.pixels[py as usize * canvas.width + px as usize] =
                    bg[(dy * radius + dx) as usize];
            } else if sd > -8 {
                let cov = (((8 - sd) * 255) / 16).clamp(0, 255) as u32;
                let inv = 255 - cov;
                let idx = py as usize * canvas.width + px as usize;
                let fg_px = canvas.pixels[idx];
                let bg_px = bg[(dy * radius + dx) as usize];
                let (fr, fg, fb) = Color::from_pixel(fg_px, canvas.format);
                let (br, bgc, bb) = Color::from_pixel(bg_px, canvas.format);
                let rr = ((fr as u32 * cov + br as u32 * inv + 127) / 255) as u8;
                let rg = ((fg as u32 * cov + bgc as u32 * inv + 127) / 255) as u8;
                let rb = ((fb as u32 * cov + bb as u32 * inv + 127) / 255) as u8;
                canvas.pixels[idx] = Color::rgb(rr, rg, rb).to_pixel(canvas.format);
            }
        }
    }
}
