use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_inner_specular_rim, draw_line_aa, draw_soft_shadow, draw_window_shadow, fill_circle_aa,
    fill_rounded_rect, fill_rounded_rect_vgradient, isqrt_u64, stroke_circle_subpixel,
    stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{task, timer};

use crate::app_host::{AppCmd, AppHost};
use crate::apps::browser::BrowserApp;
use crate::apps::{AppAction, AppContext, AppId, AppState};
use crate::dock::{Dock, DOCK_H};
use crate::menubar::MENUBAR_H;
use crate::theme::Theme;

pub const TITLEBAR_H: i32 = 34;
const WIN_RADIUS: i32 = 16;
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
    pub host: AppHost,
    pub last_surface_seq: u64,
    pub last_ctx_sig: (crate::theme::ThemeMode, crate::theme::AccentColor, crate::i18n::Language, bool),
    /// The program draws all of its window, title bar included (some Windows programs).
    pub own_frame: bool,
    /// The user cannot change its size (dialogs of Windows programs).
    pub fixed: bool,
    /// When the size of a Linux or Windows program's window was last changed from here.
    pub sized_ms: u64,
    /// See [`WindowManager::on_hover`].
    pub hovered: bool,
    pub linux_meta: Option<(u32, u64, (u32, u32), (u32, u32))>,
    pub last_win_info: Option<(bool, bool, bool, i32, i32)>,
}

impl Window {
    pub fn has_unified_toolbar(&self) -> bool {
        self.own_frame || matches!(self.app_id, AppId::Browser | AppId::Explorer)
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SnapZone {
    None,
    Left,
    Right,
    Top,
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
    snap_preview: SnapZone,
    last_tb_click_id: Option<u32>,
    last_tb_click_ms: u64,
    anims: Vec<WinAnim>,
    last_format: PixelFormat,
    last_ctx: Option<AppContext>,
    last_w: usize,
    last_h: usize,
    /// `soli::wl::changes()` when Linux windows were last looked at.
    linux_seen: u64,
    /// Where in its window the mouse button went down (a program may then ask to be moved).
    press: (i32, i32),
}

/// What is left to do after [`WindowManager::present_linux`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinuxFrame {
    Done,
    /// Compose the desktop now.
    Compose,
    /// Something the Dock covers changed: compose when convenient.
    Later,
}

impl WindowManager {
    pub fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_id: 1,
            drag: DragMode::None,
            snap_preview: SnapZone::None,
            last_tb_click_id: None,
            last_tb_click_ms: 0,
            anims: Vec::new(),
            last_format: PixelFormat::Bgrx,
            last_ctx: None,
            last_w: 1280,
            last_h: 800,
            linux_seen: 0,
            press: (0, 0),
        }
    }

    pub fn is_animating(&self) -> bool {
        !self.anims.is_empty()
            || self.windows.iter().any(|w| !w.minimized && w.host.snapshot().oreo_animating)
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
        let win_ref = &self.windows;
        let _ = win_ref;
        for id in to_unminimize {
            if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                w.minimized = false;
                w.host.send(AppCmd::SetMinimized(false));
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

        let unified = matches!(app_id, AppId::Browser | AppId::Explorer);
        let cw = w;
        let ch = if unified { h } else { (h - TITLEBAR_H).max(0) };
        let ctx_copy = *ctx;
        let host = AppHost::spawn(id, app_id, unified, cw, ch, self.last_format, ctx_copy, move || {
            AppState::new(app_id, &ctx_copy)
        });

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
            host,
            last_surface_seq: 0,
            last_ctx_sig: (ctx.theme_mode, ctx.accent, ctx.lang, ctx.cursor_blink_on),
            own_frame: false,
            fixed: false,
            sized_ms: 0,
            linux_meta: None,
            hovered: false,
            last_win_info: None,
        });
        if crate::prefs::power_mode() != crate::prefs::PowerMode::PowerSaver {
            self.anims.push(WinAnim::Open {
                win_id: id,
                start_ms: crate::theme::anim_start_ms(),
                sw: 0,
                sh: 0,
                pixels: Vec::new(),
            });
        }
        id
    }

    pub fn focus_or_open(&mut self, app_id: AppId, ctx: &AppContext) -> u32 {
        if app_id == AppId::Chromium {
            return self.open_chromium(ctx, "");
        }
        if let Some(idx) = self.windows.iter().rposition(|w| w.app_id == app_id && w.linux_meta.is_none()) {
            let was_min = self.windows[idx].minimized;
            let mut win = self.windows.remove(idx);
            let id = win.id;
            if was_min {
                if crate::prefs::power_mode() == crate::prefs::PowerMode::PowerSaver {
                    win.minimized = false;
                    win.host.send(AppCmd::SetMinimized(false));
                } else {
                    let (dock_cx, dock_y) = self.dock_point_for(win.app_id);
                    let rect = win.rect();
                    let (sw, sh, pixels) = Self::snapshot_win(&win, self.last_format, ctx);
                    if !pixels.is_empty() {
                        win.minimized = true;
                        win.host.send(AppCmd::SetMinimized(true));
                        self.anims.push(WinAnim::Restore {
                            win_id: id,
                            rect,
                            dock_cx,
                            dock_y,
                            start_ms: crate::theme::anim_start_ms(),
                            sw,
                            sh,
                            pixels,
                        });
                    } else {
                        win.minimized = false;
                        win.host.send(AppCmd::SetMinimized(false));
                    }
                }
            }
            self.windows.push(win);
            return id;
        }
        let (dw, dh) = app_id.default_size();
        let cascade = (self.windows.len() as i32 % 6) * 26;
        let min_x = 24;
        let max_x = (ctx.fb_width as i32 - dw - 24).max(min_x);
        let x = ((ctx.fb_width as i32 - dw) / 2 + cascade - 40).clamp(min_x, (max_x).max(min_x));
        let min_y = MENUBAR_H + 8;
        let max_y = (ctx.fb_height as i32 - dh - DOCK_H - 8).max(min_y);
        let y = ((ctx.fb_height as i32 - dh - DOCK_H) / 2 + cascade - 16).clamp(min_y, (max_y).max(min_y));
        self.open_app_at(app_id, x, y, ctx)
    }

    pub fn open_about(&mut self, ctx: &AppContext) {
        self.open_settings_tab(crate::apps::settings::SettingsTab::System, ctx);
    }

    pub fn open_settings_tab(&mut self, tab: crate::apps::settings::SettingsTab, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Settings, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenSettingsTab(tab));
        }
    }

    pub fn open_note_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Notes, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenNoteFile(String::from(path)));
        }
    }

    pub fn open_photo_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Photos, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenPhotoFile(String::from(path)));
        }
    }

    pub fn open_audio_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Audiox, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenAudioFile(String::from(path)));
        }
    }

    pub fn open_pdf_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::PdFer, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenPdfFile(String::from(path)));
        }
    }

    pub fn open_zip_file(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Zipper, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenZipFile(String::from(path)));
        }
    }

    pub fn open_explorer_dir(&mut self, path: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Explorer, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenExplorerDir(String::from(path)));
        }
    }

    /// RionAI: start a Dolphin download of `url`.
    pub fn dolphin_download(&mut self, url: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Dolphin, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::DolphinDownload(String::from(url)));
        }
    }

    /// RionAI: new Craft project `name` with the OrbytScript RionAI generated.
    pub fn craft_create_project(&mut self, name: &str, desc: &str, code: Option<&str>, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Craft, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::CraftCreateProject {
                name: String::from(name),
                desc: String::from(desc),
                code: code.map(String::from),
            });
        }
    }

    /// A prompt an app (Craft's AI tab) wants RionAI to handle.
    pub fn take_rion_request(&mut self) -> Option<String> {
        for w in self.windows.iter() {
            if w.app_id == AppId::Craft {
                if let Some(q) = w.host.take_rion_request() {
                    return Some(q);
                }
            }
        }
        None
    }

    pub fn open_browser_url(&mut self, url: &str, ctx: &AppContext) {
        let id = self.focus_or_open(AppId::Browser, ctx);
        if let Some(win) = self.windows.iter().find(|w| w.id == id) {
            win.host.send(AppCmd::OpenBrowserUrl(String::from(url)));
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
                let title = alloc::format!("{} (Prueba)", pkg.name);
                let app_id = AppId::Orp(0);
                let (dw, dh) = app_id.default_size();
                let (min_w, min_h) = app_id.min_size();
                let pid = task::spawn_process("orp_preview", app_id.mem_kb());
                let id = self.next_id;
                self.next_id += 1;
                let min_x = 24;
                let max_x = (ctx.fb_width as i32 - dw - 24).max(min_x);
                let x = ((ctx.fb_width as i32 - dw) / 2 + 24).clamp(min_x, (max_x).max(min_x));
                let min_y = MENUBAR_H + 8;
                let max_y = (ctx.fb_height as i32 - dh - DOCK_H - 8).max(min_y);
                let y = ((ctx.fb_height as i32 - dh - DOCK_H) / 2).clamp(min_y, (max_y).max(min_y));
                let path_owned = String::from(path);
                let host = AppHost::spawn(
                    id,
                    app_id,
                    false,
                    dw,
                    (dh - TITLEBAR_H).max(0),
                    self.last_format,
                    *ctx,
                    move || AppState::OrpRunner(crate::orp::OrpRunnerApp::from_package(&pkg, &path_owned)),
                );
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
                    host,
                    last_surface_seq: 0,
                    last_ctx_sig: (ctx.theme_mode, ctx.accent, ctx.lang, ctx.cursor_blink_on),
                    own_frame: false,
                    fixed: false,
                    sized_ms: 0,
                    linux_meta: None,
                    hovered: false,
                    last_win_info: None,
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

    /// Refreshes open Explorer windows after the shared filesystem changes.
    pub fn refresh_explorers(&mut self) {
        for win in &self.windows {
            if win.app_id == AppId::Explorer {
                win.host.send(AppCmd::Refresh);
            }
        }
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
            if !self.windows[idx].minimized
                && crate::prefs::power_mode() != crate::prefs::PowerMode::PowerSaver
            {
                if let Some(ctx) = self.last_ctx {
                    let rect = self.windows[idx].rect();
                    let (sw, sh, pixels) = Self::snapshot_win(&self.windows[idx], self.last_format, &ctx);
                    if !pixels.is_empty() {
                        self.anims.push(WinAnim::Close {
                            rect,
                            start_ms: crate::theme::anim_start_ms(),
                            sw,
                            sh,
                            pixels,
                        });
                    }
                }
            }
            let pid = self.windows[idx].pid;
            let win = self.windows.remove(idx);
            if win.host.is_hung() {
                // Not responding: closing it is a force quit.
                win.host.force_quit();
                crate::reports::add(crate::reports::Kind::Hang, &win.title, "no respondía y se ha cerrado");
            } else {
                win.host.shutdown();
            }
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
        if crate::prefs::power_mode() != crate::prefs::PowerMode::PowerSaver {
            if let Some(ctx) = self.last_ctx {
                let (dock_cx, dock_y) = self.dock_point_for(app_id);
                let (sw, sh, pixels) = Self::snapshot_win(&self.windows[idx], self.last_format, &ctx);
                if !pixels.is_empty() {
                    self.anims.push(WinAnim::Minimize {
                        rect,
                        dock_cx,
                        dock_y,
                        start_ms: crate::theme::anim_start_ms(),
                        sw,
                        sh,
                        pixels,
                    });
                }
            }
        }
        self.windows[idx].minimized = true;
        self.windows[idx].host.send(AppCmd::SetMinimized(true));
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
        if win.fixed && !win.maximized {
            return;
        }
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
        let cr = win.content_rect();
        win.host.send(AppCmd::Resize { w: cr.w, h: cr.h });
    }

    pub fn toggle_maximize_focused(&mut self, screen_w: usize, screen_h: usize) {
        if let Some(id) = self.focused_window().map(|w| w.id) {
            self.toggle_maximize_id(id, screen_w, screen_h);
        }
    }

    fn snap_rect(zone: SnapZone, screen_w: usize, screen_h: usize) -> Rect {
        let sw = (screen_w as i32).max(320);
        let top = MENUBAR_H + 6;
        let avail_h = (screen_h as i32 - top - DOCK_H - 16).max(200);
        match zone {
            SnapZone::Left => Rect::new(8, top, (sw / 2 - 12).max(220), avail_h),
            SnapZone::Right => {
                let lx = sw / 2 + 4;
                Rect::new(lx, top, (sw - lx - 8).max(220), avail_h)
            }
            SnapZone::Top => Rect::new(10, MENUBAR_H + 8, sw - 20, screen_h as i32 - MENUBAR_H - DOCK_H - 26),
            SnapZone::None => Rect::new(0, 0, 0, 0),
        }
    }

    fn snap_window(&mut self, win_id: u32, zone: SnapZone, screen_w: usize, screen_h: usize) {
        if zone == SnapZone::None {
            return;
        }
        let target = Self::snap_rect(zone, screen_w, screen_h);
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == win_id) {
            if win.fixed {
                return;
            }
            if !win.maximized {
                win.saved_rect = win.rect();
            }
            win.x = target.x;
            win.y = target.y;
            win.w = target.w.max(win.min_w);
            win.h = target.h.max(win.min_h);
            win.maximized = zone == SnapZone::Top;
            let cr = win.content_rect();
            win.host.send(AppCmd::Resize { w: cr.w, h: cr.h });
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

    pub fn window_summaries(&self) -> Vec<(u32, AppId, String, bool)> {
        self.windows
            .iter()
            .rev()
            .map(|w| (w.id, w.app_id, w.title.clone(), w.minimized))
            .collect()
    }

    /// Brings back the program (Windows or Linux) minimized last: they live under
    /// TranslateKit's icon in the Dock. False if there is none.
    pub fn restore_program(&mut self) -> bool {
        let hidden = |w: &&Window| w.minimized && w.linux_meta.is_some() && w.app_id == AppId::TranslateKit;
        let Some(id) = self.windows.iter().rev().find(hidden).map(|w| w.id) else {
            return false;
        };
        self.focus_window_by_id(id);
        true
    }

    pub fn focus_window_by_id(&mut self, win_id: u32) {
        let Some(idx) = self.windows.iter().position(|w| w.id == win_id) else {
            return;
        };
        let mut win = self.windows.remove(idx);
        if win.minimized {
            if crate::prefs::power_mode() != crate::prefs::PowerMode::PowerSaver {
                if let Some(ctx) = self.last_ctx {
                    let (dock_cx, dock_y) = self.dock_point_for(win.app_id);
                    let (sw, sh, pixels) = Self::snapshot_win(&win, self.last_format, &ctx);
                    if !pixels.is_empty() {
                        self.anims.push(WinAnim::Restore {
                            win_id: win.id,
                            rect: win.rect(),
                            dock_cx,
                            dock_y,
                            start_ms: crate::theme::anim_start_ms(),
                            sw,
                            sh,
                            pixels,
                        });
                    } else {
                        win.minimized = false;
                    }
                } else {
                    win.minimized = false;
                }
            } else {
                win.minimized = false;
            }
        }
        self.windows.push(win);
        self.sync_app_window_info();
    }

    pub fn minimize_all(&mut self) {
        for w in &mut self.windows {
            w.minimized = true;
            w.host.send(AppCmd::SetMinimized(true));
        }
        self.sync_app_window_info();
    }

    pub fn kill_by_pid(&mut self, pid: u32) {
        if let Some(idx) = self.windows.iter().position(|w| w.pid == pid) {
            let win = self.windows.remove(idx);
            win.host.shutdown();
        }
        let _ = task::kill_process(pid);
    }

    pub fn sync_app_window_info(&mut self) {
        let focused_id = self.focused_window().map(|w| w.id);
        for w in &mut self.windows {
            if !matches!(w.app_id, AppId::Craft | AppId::Orp(_)) {
                continue;
            }
            let cr = w.content_rect();
            let focused = Some(w.id) == focused_id && !w.minimized;
            let sig = (!w.minimized, w.minimized, focused, cr.w, cr.h);
            if w.last_win_info == Some(sig) {
                continue;
            }
            w.last_win_info = Some(sig);
            let info = crate::orbytscript::AppWindowInfo {
                open: true,
                visible: !w.minimized,
                minimized: w.minimized,
                focused,
                maximized: w.maximized,
                width: cr.w,
                height: cr.h,
            };
            w.host.send(AppCmd::SyncWindowInfo(info));
        }
    }

    /// Chromium (Dock, Launchpad): brings its window forward, or starts it with Soli; if it is not
    /// installed yet, TranslateKit installs it and then opens it.
    /// `url`: a page to open in it, or "".
    fn open_chromium(&mut self, ctx: &AppContext, url: &str) -> u32 {
        // With one running, a second one hands it the page and ends.
        let page = url.starts_with("http");
        if page && soli::is_running("chromium") {
            let _ = soli::launch(Self::chromium_request(url));
        }
        if let Some(id) = self.windows.iter().rev().find(|w| w.app_id == AppId::Chromium && w.linux_meta.is_some()).map(|w| w.id) {
            self.focus_window_by_id(id);
            return id;
        }
        // Already starting (its window takes a few seconds to appear).
        if soli::is_running("chromium") {
            return 0;
        }
        if soli::enabled() && soli::apt::complete("chromium") {
            if soli::launch(Self::chromium_request(if page { url } else { "" })).is_ok() {
                return 0;
            }
        }
        let id = self.focus_or_open(AppId::TranslateKit, ctx);
        crate::apps::translatekit::request_open("chromium");
        id
    }

    fn chromium_request(url: &str) -> soli::RunRequest {
        soli::RunRequest {
            program: String::from("chromium"),
            args: if url.is_empty() { Vec::new() } else { alloc::vec![String::from(url)] },
            env: Vec::new(),
            stdin: Vec::new(),
            cwd: String::from("/root"),
            budget_ms: 1 << 40,
            heap_mb: 768,
            own_memory: true,
        }
    }

    /// Opens, updates and closes the windows of Linux programs (Soli's display server).
    fn sync_linux_windows(&mut self) -> bool {
        let list = soli::wl::windows();
        let mut changed = false;
        for (lwin, ask) in soli::wl::take_asks() {
            let Some(w) = self.windows.iter().find(|w| w.linux_meta.is_some_and(|m| m.0 == lwin)) else { continue };
            let (id, maximized) = (w.id, w.maximized);
            changed = true;
            match ask {
                soli::wl::Ask::Move => {
                    if matches!(self.drag, DragMode::Content { win_id } if win_id == id) && !maximized {
                        self.drag = DragMode::Move { win_id: id, off_x: self.press.0, off_y: self.press.1 };
                        soli::wl::send(soli::wl::Input::Button { win: lwin, button: soli::wl::BTN_LEFT, pressed: false });
                    }
                }
                soli::wl::Ask::Maximize(on) => {
                    if on != maximized {
                        self.toggle_maximize_id(id, self.last_w, self.last_h);
                    }
                }
                soli::wl::Ask::Minimize => self.minimize_window(id),
            }
        }
        let gone: Vec<u32> = self
            .windows
            .iter()
            .filter_map(|w| match w.linux_meta {
                Some((lwin, _, _, _)) if !list.iter().any(|x| x.0 == lwin) => Some(w.id),
                _ => None,
            })
            .collect();
        for id in gone {
            self.close_window(id);
            changed = true;
        }
        let sizing = match self.drag {
            DragMode::Resize { win_id, .. } => Some(win_id),
            _ => None,
        };
        for (id, title, iw, ih, serial) in list {
            if crate::apps::linuxwin::dismissed(id) {
                continue;
            }
            let (own_frame, fixed, windows) = soli::wl::with_window(id, |w| (w.own_frame, w.fixed, w.windows)).unwrap_or((false, false, false));
            if let Some(w) = self
                .windows
                .iter_mut()
                .find(|w| w.linux_meta.is_some_and(|m| m.0 == id))
            {
                if !title.is_empty() && w.title != title {
                    // Chromium's windows show Chromium's icon in the Dock.
                    w.app_id = if title.contains("Chromium") { AppId::Chromium } else { AppId::TranslateKit };
                    w.title = title;
                    changed = true;
                }
                w.fixed = fixed;
                if w.own_frame != own_frame {
                    // It gained or lost its title bar: what it shows stays where it is.
                    w.own_frame = own_frame;
                    let by = if own_frame { -TITLEBAR_H } else { TITLEBAR_H };
                    if !w.maximized {
                        w.h += by;
                        w.y = (w.y - by).max(MENUBAR_H);
                    }
                    changed = true;
                }
                let cr = w.content_rect();
                let maximized = w.maximized;
                let Some((_, ref mut l_serial, ref mut l_img, ref mut l_asked)) = w.linux_meta else {
                    continue;
                };
                if *l_serial != serial {
                    *l_serial = serial; // shown by present_linux
                }
                if (iw, ih) != *l_img {
                    *l_img = (iw, ih);
                    changed = true;
                    if (iw, ih) != *l_asked && !maximized && !(windows && sizing == Some(w.id)) {
                        *l_asked = (iw, ih);
                        w.w = iw as i32;
                        w.h = ih as i32 + if w.own_frame { 0 } else { TITLEBAR_H };
                        let ncr = w.content_rect();
                        w.host.send(AppCmd::Resize { w: ncr.w, h: ncr.h });
                        changed = true;
                    }
                    continue;
                }
                let want = (cr.w.max(1) as u32, cr.h.max(1) as u32);
                // A program with a size of its own: the window goes back to it.
                if windows {
                    let settled = sizing != Some(w.id) && timer::uptime_ms() > w.sized_ms + 1000;
                    if want == *l_asked && want != (iw, ih) && settled && !maximized {
                        *l_asked = (iw, ih);
                        w.w = iw as i32;
                        w.h = ih as i32 + if own_frame { 0 } else { TITLEBAR_H };
                        let ncr = w.content_rect();
                        w.host.send(AppCmd::Resize { w: ncr.w, h: ncr.h });
                        changed = true;
                        continue;
                    }
                }
                if want != *l_asked {
                    w.sized_ms = timer::uptime_ms();
                    *l_asked = want;
                    soli::wl::send(soli::wl::Input::Resize { win: id, w: want.0, h: want.1, max: maximized });
                }
                continue;
            }
            if iw <= 2 || ih <= 2 {
                continue; // a helper window with nothing to see
            }
            let cascade = (self.windows.len() as i32 % 6) * 26;
            let bar = if own_frame { 0 } else { TITLEBAR_H };
            let (w, h) = (iw as i32, ih as i32 + bar);
            let x = ((self.last_w as i32 - w) / 2 + cascade).min(self.last_w as i32 - w - 8).max(8);
            let y = ((self.last_h as i32 - h) / 2 + cascade).min(self.last_h as i32 - h - DOCK_H - 12).max(MENUBAR_H + 6);
            let pid = task::spawn_process("soli-ventana", 0);
            let wid = self.next_id;
            self.next_id += 1;
            let ctx = self.last_ctx.unwrap_or(AppContext {
                theme_mode: crate::theme::ThemeMode::Dark,
                accent: crate::theme::AccentColor::Blue,
                wallpaper: orbyt_gfx::wallpaper::WallpaperKind::ObsidianOrbit,
                lang: crate::prefs::language(),
                fb_width: self.last_w,
                fb_height: self.last_h,
                cursor_blink_on: true,
            });
            let host = AppHost::spawn(
                wid,
                AppId::TranslateKit,
                false,
                w,
                (h - bar).max(0),
                self.last_format,
                ctx,
                move || {
                    let mut app = crate::apps::linuxwin::LinuxWinApp::new(id, iw, ih);
                    app.serial = serial;
                    AppState::LinuxWin(app)
                },
            );
            let linux_app = if title.contains("Chromium") { AppId::Chromium } else { AppId::TranslateKit };
            self.windows.push(Window {
                id: wid,
                pid,
                app_id: linux_app,
                title: if title.is_empty() { String::from("Linux") } else { title },
                x,
                y,
                w,
                h,
                min_w: 160,
                min_h: 100 + bar,
                minimized: false,
                maximized: false,
                saved_rect: Rect::new(x, y, w, h),
                host,
                last_surface_seq: 0,
                last_ctx_sig: (ctx.theme_mode, ctx.accent, ctx.lang, ctx.cursor_blink_on),
                own_frame,
                fixed,
                sized_ms: 0,
                linux_meta: Some((id, serial, (iw, ih), (iw, ih))),
                hovered: false,
                last_win_info: None,
            });
            // Larger than the screen: it opens filling it.
            let (sw, sh) = (self.last_w, self.last_h);
            if windows && !fixed && (w > sw as i32 - 16 || h > sh as i32 - MENUBAR_H - DOCK_H - 14) {
                if let Some(v) = self.windows.last_mut() {
                    v.w = v.w.min(sw as i32 - 60);
                    v.h = v.h.min(sh as i32 - MENUBAR_H - DOCK_H - 40);
                }
                self.toggle_maximize_id(wid, sw, sh);
            }
            changed = true;
        }
        changed
    }

    /// Puts what changed in the windows of Linux programs on `canvas`, without composing the
    /// rest of the desktop again; `show` receives each part drawn. `free` is false while
    /// something may be over the windows, and `dock` is where the Dock is. Returns whether
    /// everything has to be composed (now or, for what the Dock covers, `Later`).
    pub fn present_linux(&mut self, canvas: &mut Canvas, free: bool, dock: Rect, show: &mut dyn FnMut(&Canvas, Rect)) -> LinuxFrame {
        let now = soli::wl::changes();
        if now == self.linux_seen {
            return LinuxFrame::Done;
        }
        self.linux_seen = now;
        if self.sync_linux_windows() || !free || !self.anims.is_empty() {
            return LinuxFrame::Compose;
        }
        let mut res = LinuxFrame::Done;
        for i in 0..self.windows.len() {
            let w = &self.windows[i];
            let Some((id, ..)) = w.linux_meta else { continue };
            let Some((x0, y0, x1, y1)) = soli::wl::take_damage(id) else { continue };
            if w.minimized {
                continue;
            }
            let cr = w.content_rect();
            let part = Rect::new(cr.x + x0, cr.y + y0, x1 - x0, y1 - y0)
                .intersect(Rect::new(cr.x + 1, cr.y, cr.w - 2, cr.h - 2))
                .intersect(Rect::new(0, MENUBAR_H, canvas.width as i32, canvas.height as i32 - MENUBAR_H));
            if part.is_empty() {
                continue;
            }
            // Another window (or its shadow) over it.
            let over = |o: &Window| {
                let r = o.rect();
                !o.minimized && !Rect::new(r.x - 40, r.y - 40, r.w + 80, r.h + 80).intersect(part).is_empty()
            };
            if w.host.is_hung() || self.windows[i + 1..].iter().any(over) {
                return LinuxFrame::Compose;
            }
            // Rows the Dock or the rounded corners touch are left for the whole composition.
            let mut limit = cr.bottom() - if w.own_frame { 2 } else { WIN_RADIUS };
            if part.right() > dock.x && part.x < dock.right() {
                limit = limit.min(dock.y);
            }
            let free_part = Rect::new(part.x, part.y, part.w, part.h.min(limit - part.y));
            if part.bottom() > limit {
                res = LinuxFrame::Later;
            }
            if free_part.h > 0 && crate::apps::linuxwin::draw(canvas, id, cr, free_part) {
                show(canvas, free_part);
            }
        }
        res
    }

    /// Checks whether any app thread rendered a new offscreen frame or crashed, and reaps finished threads.
    pub fn sync_surfaces(&mut self, ctx: &AppContext) -> bool {
        orbyt_kernel::thread::reap_finished();
        let mut changed = false;
        let asked = crate::apps::browser::OPEN_IN_CHROMIUM.lock().take();
        if let Some(url) = asked {
            self.open_chromium(ctx, &url);
            changed = true;
        }

        let faults = orbyt_kernel::thread::take_faulted();
        for f in faults {
            // What works in the background has no window: that is told, not asked about.
            match self.windows.iter().find(|w| w.host.thread_id == f.id) {
                Some(w) => crate::reports::add(crate::reports::Kind::Crash, &w.title, &f.reason),
                None => {
                    crate::notifications::push(
                        "system_fault",
                        "Sistema",
                        "App cerrada por fallo",
                        &alloc::format!("{} se cerró para proteger OrbytOS: {}", f.name, f.reason),
                        crate::notifications::NotifKind::Error,
                    );
                }
            }
            let bad_ids: Vec<u32> = self
                .windows
                .iter()
                .filter(|w| w.host.thread_id == f.id)
                .map(|w| w.id)
                .collect();
            for wid in bad_ids {
                self.close_window(wid);
                changed = true;
            }
        }

        let ctx_sig = (ctx.theme_mode, ctx.accent, ctx.lang, ctx.cursor_blink_on);
        for w in &mut self.windows {
            if w.last_ctx_sig != ctx_sig {
                w.last_ctx_sig = ctx_sig;
                w.host.send(AppCmd::UpdateCtx(*ctx));
            }
            let s = w.host.surface_seq();
            if s != w.last_surface_seq {
                w.last_surface_seq = s;
                if !w.minimized {
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn drain_host_actions(&self) -> Vec<AppAction> {
        let mut out = Vec::new();
        for w in &self.windows {
            out.extend(w.host.drain_actions());
        }
        out
    }

    pub fn tick_apps(&mut self) -> bool {
        self.sync_app_window_info();
        let mut changed = crate::apps::audiox::tick_global();
        changed |= self.sync_linux_windows();
        for w in &mut self.windows {
            let s = w.host.surface_seq();
            if s != w.last_surface_seq {
                w.last_surface_seq = s;
                if !w.minimized {
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn tick_camera_apps(&mut self) -> bool {
        false
    }

    /// Returns true if any Phone Mirroring window is currently open.
    pub fn has_phone_mirror_open(&self) -> bool {
        self.windows.iter().any(|w| w.app_id == AppId::PhoneMirror)
    }

    pub fn tick_phone_mirror_fast(&mut self) -> crate::apps::phone_mirror::MirrorTickResult {
        crate::apps::phone_mirror::MirrorTickResult::None
    }

    pub fn render_topmost_phone_screen(&self, _canvas: &mut Canvas, _screen: Rect) -> bool {
        false
    }

    pub fn tick_phone_mirror(&mut self) -> bool {
        false
    }

    pub fn browser_loading(&self) -> bool {
        if crate::apps::audiox::is_playing() {
            return true;
        }
        self.windows
            .iter()
            .any(|w| !w.minimized && w.host.snapshot().is_loading)
    }

    pub fn has_running_clock(&self) -> (bool, bool) {
        let mut any_open = false;
        let mut fast = false;
        for w in &self.windows {
            if !w.minimized && w.app_id == AppId::Clock {
                let snap = w.host.snapshot();
                any_open = any_open || snap.clock_open;
                fast = fast || snap.clock_fast;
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

            crate::glassui::window_shadow(canvas, r, WIN_RADIUS, is_focused);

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

            draw_inner_specular_rim(
                canvas,
                r.x,
                r.y,
                r.w,
                r.h,
                WIN_RADIUS,
                theme.window_highlight,
                theme.glass_top,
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
        if self.snap_preview != SnapZone::None {
            let sr = Self::snap_rect(self.snap_preview, canvas.width, canvas.height);
            let theme = self
                .last_ctx
                .map(|c| Theme::from_settings(c.theme_mode, c.accent))
                .unwrap_or_else(|| Theme::from_settings(crate::theme::ThemeMode::Dark, crate::theme::AccentColor::Blue));
            if crate::widgets::blur_allowed() {
                canvas.blur_rect_glass(sr.x, sr.y, sr.w, sr.h);
            }
            fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, WIN_RADIUS, theme.accent.with_alpha(48));
            draw_inner_specular_rim(
                canvas,
                sr.x,
                sr.y,
                sr.w,
                sr.h,
                WIN_RADIUS,
                theme.window_highlight,
                theme.glass_top,
            );
            stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, WIN_RADIUS, theme.accent.with_alpha(190));
        }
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
            if w.rect().contains(mx, my) || (!w.maximized && !w.fixed && resize_edges(w.rect(), mx, my) != 0) {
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
            if dx * dx + dy * dy <= 64 && !self.windows[top_idx].own_frame {
                match i {
                    0 => self.close_window(win_id),
                    1 => self.minimize_window(win_id),
                    _ => self.toggle_maximize_id(win_id, ctx.fb_width, ctx.fb_height),
                }
                return (true, AppAction::None);
            }
        }

        let r = self.windows[top_idx].rect();
        self.press = (mx - r.x, my - r.y);

        // Resize from any edge or corner (not while maximized).
        let edges = if self.windows[top_idx].maximized || self.windows[top_idx].fixed { 0 } else { resize_edges(r, mx, my) };
        if edges != 0 {
            self.drag = DragMode::Resize { win_id, edges, start_mx: mx, start_my: my, orig: r };
            return (true, AppAction::None);
        }

        let is_drag = if self.windows[top_idx].has_unified_toolbar() {
            match self.windows[top_idx].app_id {
                AppId::Browser => BrowserApp::is_drag_region_rect(r, mx, my),
                AppId::Explorer => {
                    if my >= r.y && my < r.y + 52 {
                        let snap = self.windows[top_idx].host.snapshot();
                        if snap.explorer_modal {
                            false
                        } else {
                            let lx = mx - r.x;
                            let ly = my - r.y;
                            !snap.explorer_toolbar_hits.iter().any(|hr| hr.contains(lx, ly))
                        }
                    } else {
                        false
                    }
                }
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
        self.windows[top_idx].host.send(AppCmd::MouseDown {
            x: mx - cr.x,
            y: my - cr.y,
            ctx: *ctx,
        });
        self.drag = DragMode::Content { win_id };
        (true, AppAction::None)
    }

    /// The pointer moved with no button down (`covered`: over something else than the windows).
    /// Only for RionAI, which lights up what is under it.
    pub fn on_hover(&mut self, mx: i32, my: i32, covered: bool) {
        let top = self.windows.iter().rposition(|w| !w.minimized && w.rect().contains(mx, my)).filter(|_| !covered);
        for (i, w) in self.windows.iter_mut().enumerate() {
            if w.app_id != AppId::RionAi || w.minimized {
                continue;
            }
            if top == Some(i) {
                let cr = w.content_rect();
                w.host.send(AppCmd::MouseHover { x: mx - cr.x, y: my - cr.y });
                w.hovered = true;
            } else if core::mem::take(&mut w.hovered) {
                w.host.send(AppCmd::MouseHover { x: -1, y: -1 });
            }
        }
    }

    pub fn on_mouse_move(&mut self, mx: i32, my: i32, screen_w: usize, screen_h: usize) -> bool {
        match self.drag {
            DragMode::None => {
                // Pointer hover for apps that react to it (Orbit: :hover and mouse events).
                for w in self.windows.iter_mut().rev() {
                    if w.minimized {
                        continue;
                    }
                    if !w.rect().contains(mx, my) {
                        continue;
                    }
                    if matches!(w.app_id, AppId::Browser | AppId::TranslateKit)
                        || w.linux_meta.is_some()
                    {
                        let cr = w.content_rect();
                        w.host.send(AppCmd::MouseHover {
                            x: mx - cr.x,
                            y: my - cr.y,
                        });
                    }
                    return false;
                }
                false
            }
            DragMode::Move { win_id, off_x, off_y } => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                    w.maximized = false;
                    w.x = (mx - off_x).clamp(-w.w + 80, (screen_w as i32 - 80).max(-w.w + 80));
                    w.y = (my - off_y).clamp(MENUBAR_H, (screen_h as i32 - 48).max(MENUBAR_H));
                }
                self.snap_preview = if mx <= 12 {
                    SnapZone::Left
                } else if mx >= screen_w as i32 - 12 {
                    SnapZone::Right
                } else if my <= MENUBAR_H + 6 {
                    SnapZone::Top
                } else {
                    SnapZone::None
                };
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
                    let ncr = w.content_rect();
                    w.host.send(AppCmd::Resize { w: ncr.w, h: ncr.h });
                }
                true
            }
            DragMode::Content { win_id } => {
                if soli::wl::dragging() {
                    // Something of a Linux or Windows program is being dragged: the window
                    // below is told, not the one where it began.
                    if let Some(w) = self.windows.iter().rev().find(|w| !w.minimized && w.rect().contains(mx, my)) {
                        if let Some(m) = w.linux_meta {
                            let cr = w.content_rect();
                            soli::wl::send(soli::wl::Input::Motion { win: m.0, x: mx - cr.x, y: my - cr.y });
                        }
                    }
                    return false;
                }
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                    let cr = w.content_rect();
                    w.host.send(AppCmd::MouseDrag {
                        x: mx - cr.x,
                        y: my - cr.y,
                    });
                }
                false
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
            let e = if w.maximized || w.fixed { 0 } else { resize_edges(r, mx, my) };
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
        self.on_mouse_up_at(i32::MIN, i32::MIN);
    }

    pub fn on_mouse_up_at(&mut self, mx: i32, my: i32) {
        match self.drag {
            DragMode::Move { win_id, .. } => {
                let zone = self.snap_preview;
                self.snap_preview = SnapZone::None;
                if zone != SnapZone::None {
                    self.snap_window(win_id, zone, self.last_w, self.last_h);
                }
            }
            DragMode::Content { win_id } => {
                let running = self.running_apps();
                let over_trash = Dock::is_over_trash(self.last_w, self.last_h, mx, my, &running);
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == win_id) {
                    if over_trash {
                        w.host.send(AppCmd::DropOnTrash);
                    }
                    w.host.send(AppCmd::MouseUp);
                }
            }
            _ => {}
        }
        self.drag = DragMode::None;
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &AppContext) -> AppAction {
        if key.pressed {
            if key.alt && key.code == KeyCode::Tab {
                self.cycle_focus();
                return AppAction::None;
            }
            if key.ctrl && key.alt {
                if let Some(win_id) = self.focused_window().map(|w| w.id) {
                    match key.code {
                        KeyCode::Left => {
                            self.snap_window(win_id, SnapZone::Left, ctx.fb_width, ctx.fb_height);
                            return AppAction::None;
                        }
                        KeyCode::Right => {
                            self.snap_window(win_id, SnapZone::Right, ctx.fb_width, ctx.fb_height);
                            return AppAction::None;
                        }
                        KeyCode::Up => {
                            self.toggle_maximize_id(win_id, ctx.fb_width, ctx.fb_height);
                            return AppAction::None;
                        }
                        _ => {}
                    }
                }
            }
            if key.ctrl && matches!(key.code, KeyCode::Char('w') | KeyCode::Char('W') | KeyCode::Char('q') | KeyCode::Char('Q')) {
                self.close_focused();
                return AppAction::None;
            }
        }
        if let Some(win) = self.focused_window_mut() {
            win.host.send(AppCmd::Key { key, ctx: *ctx });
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
                win.host.send(AppCmd::Scroll {
                    x: mx - cr.x,
                    y: my - cr.y,
                    delta,
                    ctx: *ctx,
                });
                return;
            }
        }
        if let Some(win) = self.focused_window_mut() {
            let cr = win.content_rect();
            win.host.send(AppCmd::Scroll {
                x: mx - cr.x,
                y: my - cr.y,
                delta,
                ctx: *ctx,
            });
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
        let app_id = top.app_id;
        if app_id == AppId::Explorer {
            top.host.select_at_sync(mx - cr.x, my - cr.y, cr.w, cr.h);
        }
        let snap = top.host.snapshot();

        let mut items = Vec::new();
        match app_id {
            AppId::Explorer => {
                let in_sys = snap.in_system;
                if snap.has_selection {
                    items.push(ContextItem::new(tr(lang, "Abrir", "Open", "Obre"), ContextAction::ExplorerOpen(id)));
                    items.push(
                        ContextItem::new(tr(lang, "Renombrar", "Rename", "Canvia el nom"), ContextAction::ExplorerRename(id))
                            .shortcut("F2")
                            .enabled(snap.can_rename),
                    );
                    if snap.has_selected_image {
                        items.push(ContextItem::new(tr(lang, "Usar como fondo de pantalla", "Set as Wallpaper", "Fes-la servir de fons"), ContextAction::ExplorerSetWallpaper(id)));
                    }
                    items.push(
                        ContextItem::new(tr(lang, "Enviar con OrbytDrop…", "Send with OrbytDrop…", "Envia amb OrbytDrop…"), ContextAction::ExplorerShareDrop(id))
                            .enabled(snap.has_selected_file),
                    );
                    if snap.has_selected_zip {
                        items.push(ContextItem::new(tr(lang, "Extraer aquí", "Extract Here", "Extreu aquí"), ContextAction::ExplorerExtract(id)));
                    } else {
                        items.push(
                            ContextItem::new(tr(lang, "Comprimir", "Compress", "Comprimeix"), ContextAction::ExplorerCompress(id))
                                .enabled(snap.can_compress),
                        );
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
            AppId::Browser => {
                items.push(ContextItem::new(tr(lang, "Atrás", "Back", "Enrere"), ContextAction::BrowserBack(id)).enabled(snap.browser_can_back));
                items.push(ContextItem::new(tr(lang, "Recargar", "Reload", "Recarrega"), ContextAction::BrowserReload(id)).shortcut("Ctrl+R").sep());
                items.push(ContextItem::new(tr(lang, "Copiar URL", "Copy URL", "Copia URL"), ContextAction::BrowserCopyUrl(id)).shortcut("Ctrl+C"));
                items.push(
                    ContextItem::new(tr(lang, "Pegar e ir", "Paste and Go", "Enganxa i ves"), ContextAction::BrowserPasteGo(id))
                        .shortcut("Ctrl+V")
                        .enabled(crate::clipboard::has_text())
                        .sep(),
                );
                items.push(ContextItem::new(tr(lang, "Consola JavaScript", "JavaScript Console", "Consola JavaScript"), ContextAction::BrowserToggleJs(id)));
                items.push(ContextItem::new(tr(lang, "Abrir esta página en Chromium", "Open This Page in Chromium", "Obre aquesta pàgina a Chromium"), ContextAction::OpenInChromium(id)));
                items.push(ContextItem::new(tr(lang, "Motores de Orbit…", "Orbit Engines…", "Motors d'Orbit…"), ContextAction::BrowserEngines(id)).sep());
                items.push(ContextItem::new(tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), ContextAction::CloseWindow(id)));
            }
            AppId::Notes | AppId::Craft | AppId::PostIts => {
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
            AppId::Terminal => {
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
            ContextAction::CloseWindow(wid) => {
                self.close_window(wid);
            }
            ContextAction::WindowCopy(wid)
            | ContextAction::WindowCut(wid)
            | ContextAction::WindowPaste(wid)
            | ContextAction::ExplorerOpen(wid)
            | ContextAction::ExplorerRename(wid)
            | ContextAction::ExplorerSetWallpaper(wid)
            | ContextAction::ExplorerNewFolder(wid)
            | ContextAction::ExplorerTrash(wid)
            | ContextAction::ExplorerShareDrop(wid)
            | ContextAction::ExplorerCompress(wid)
            | ContextAction::ExplorerExtract(wid)
            | ContextAction::BrowserCopyUrl(wid)
            | ContextAction::BrowserPasteGo(wid)
            | ContextAction::BrowserReload(wid)
            | ContextAction::BrowserBack(wid)
            | ContextAction::BrowserEngines(wid)
            | ContextAction::OpenInChromium(wid)
            | ContextAction::BrowserToggleJs(wid) => {
                if let Some(w) = self.windows.iter().find(|w| w.id == wid) {
                    w.host.send(AppCmd::ContextMenu(act, *ctx));
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_window_body(
    canvas: &mut Canvas,
    win: &Window,
    r: Rect,
    is_focused: bool,
    theme: &Theme,
    _ctx: &AppContext,
    mx: i32,
    my: i32,
) {
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, WIN_RADIUS, theme.window_bg);

    let unified = win.has_unified_toolbar();
    if unified {
        let cr = Rect::new(r.x, r.y, r.w, r.h);
        canvas.push_clip(Rect::new(cr.x + 1, cr.y + 1, (cr.w - 2).max(0), (cr.h - 2).max(0)));
        let linux = win.own_frame && win.linux_meta.is_some_and(|m| crate::apps::linuxwin::draw(canvas, m.0, cr, cr));
        if !linux && !win.host.blit_to(canvas, cr) {
            fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, WIN_RADIUS, theme.window_bg);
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
        // Tahoe: the title bar melts into the content; only a hairline when focused.
        if is_focused {
            canvas.fill_rect(r.x + 1, r.y + TITLEBAR_H - 1, r.w - 2, 1, theme.divider.mul_alpha(140));
        }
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
    let colors = if win.fixed { [colors[0], colors[1], theme.traffic_inactive] } else { colors };

    for (i, &(cx, cy)) in centers.iter().enumerate().take(if win.own_frame { 0 } else { 3 }) {
        fill_circle_aa(canvas, cx, cy, 6, colors[i]);
        if is_focused || cluster_hovered {
            stroke_circle_subpixel(
                canvas,
                cx * 16 + 8,
                cy * 16 + 8,
                6 * 16,
                8,
                Color::rgba(0, 0, 0, 58),
            );
            canvas.blend_pixel(cx - 2, cy - 2, Color::WHITE, 95);
        }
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
            r.y + 9,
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
        let linux = win.linux_meta.is_some_and(|m| {
            let (iw, ih) = m.2;
            if (iw as i32) < cr.w || (ih as i32) < cr.h {
                canvas.fill_rect(cr.x, cr.y, cr.w, cr.h, Color::rgb(32, 32, 36));
            }
            crate::apps::linuxwin::draw(canvas, m.0, cr, Rect::new(cr.x + 1, cr.y, cr.w - 2, cr.h - 2))
        });
        if !linux && !win.host.blit_to(canvas, cr) {
            canvas.fill_rect(cr.x, cr.y, cr.w, cr.h, theme.window_bg);
            draw_text_clipped(
                canvas,
                cr.x + 16,
                cr.y + 16,
                (cr.w - 32).max(20),
                "Iniciando...",
                FontStyle::Ui12,
                theme.text_secondary,
            );
        }
        canvas.pop_clip();
    }

    let gx = r.right() - 10;
    let gy = r.bottom() - 10;
    if !win.own_frame && !win.fixed {
        draw_line_aa(canvas, gx, gy + 5, gx + 5, gy, 14, theme.text_muted.with_alpha(95));
        draw_line_aa(canvas, gx + 3, gy + 5, gx + 5, gy + 3, 14, theme.text_muted.with_alpha(95));
    }

    // Not responding (like the beach ball / "no responde"): veil the content and say so.
    if win.host.is_hung() {
        let top = if unified { r.y + 52 } else { r.y + TITLEBAR_H };
        let cr = Rect::new(r.x + 1, top, (r.w - 2).max(0), (r.bottom() - top - 1).max(0));
        canvas.push_clip(cr);
        canvas.fill_rect(cr.x, cr.y, cr.w, cr.h, Color::rgba(255, 255, 255, 110));
        let msg = alloc::format!("{} no responde", win.title);
        let hint = "Espera o cierra la ventana para forzar la salida";
        let (mw, _) = measure_text(&msg, FontStyle::Ui14Bold);
        let (hw, _) = measure_text(hint, FontStyle::Ui12);
        let pw = mw.max(hw) + 40;
        let pr = Rect::new(cr.x + (cr.w - pw) / 2, cr.y + (cr.h - 62) / 2, pw, 62);
        crate::glassui::panel(canvas, pr, 18, theme);
        draw_text_clipped(canvas, pr.x + (pr.w - mw) / 2, pr.y + 12, pw, &msg, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, pr.x + (pr.w - hw) / 2, pr.y + 34, pw, hint, FontStyle::Ui12, theme.text_secondary);
        canvas.pop_clip();
    }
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
