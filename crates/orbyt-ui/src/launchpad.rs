use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon_64, draw_search_icon};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::timer;

use crate::apps::{AppAction, AppId};
use crate::i18n;
use crate::prefs;
use crate::winapps::{self, WinApp};

/// Max grid per page (the full-size 1280×800 desktop). Smaller screens — e.g. an Oreo VM —
/// get fewer columns/rows per page and therefore more pages.
const MAX_COLS: i32 = 4;
const MAX_ROWS: i32 = 4;
const CELL_W: i32 = 186;
const CELL_H: i32 = 148;
const GRID_TOP: i32 = 104;
const ANIM_MS: u64 = 220;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchpadAnim {
    Closed,
    Opening { start_ms: u64 },
    Open,
    Closing { start_ms: u64 },
}

/// What a square of the Launchpad opens.
#[derive(Clone, Copy)]
enum Item {
    App(AppId),
    /// A program of Windows, by its place in `windows`.
    Windows(usize),
}

pub struct Launchpad {
    pub open: bool,
    anim: LaunchpadAnim,
    query: String,
    selected: usize,
    page: usize,
    swipe_acc: i32,
    swipe_last_ms: u64,
    swipe_lock_until: u64,
    kbd_nav: bool,
    filtered: Vec<Item>,
    windows: Arc<Vec<WinApp>>,
    backdrop_rgb: Vec<(u8, u8, u8)>,
    backdrop_w: usize,
    backdrop_h: usize,
    screen_w: usize,
    screen_h: usize,
}

impl Launchpad {
    pub fn new() -> Self {
        let mut lp = Self {
            open: false,
            anim: LaunchpadAnim::Closed,
            query: String::new(),
            selected: 0,
            page: 0,
            swipe_acc: 0,
            swipe_last_ms: 0,
            swipe_lock_until: 0,
            kbd_nav: false,
            filtered: Vec::new(),
            windows: Arc::default(),
            backdrop_rgb: Vec::new(),
            backdrop_w: 0,
            backdrop_h: 0,
            screen_w: 1280,
            screen_h: 800,
        };
        lp.rebuild_filter();
        lp
    }

    pub fn is_animating(&self) -> bool {
        matches!(self.anim, LaunchpadAnim::Opening { .. } | LaunchpadAnim::Closing { .. })
    }

    pub fn is_visible(&self) -> bool {
        !matches!(self.anim, LaunchpadAnim::Closed)
    }

    pub fn tick(&mut self) -> bool {
        let now = timer::uptime_ms();
        match self.anim {
            LaunchpadAnim::Opening { start_ms } => {
                if now.saturating_sub(start_ms) >= ANIM_MS {
                    self.anim = LaunchpadAnim::Open;
                }
                true
            }
            LaunchpadAnim::Closing { start_ms } => {
                if now.saturating_sub(start_ms) >= ANIM_MS {
                    self.close_immediate();
                }
                true
            }
            _ => false,
        }
    }

    pub fn close_immediate(&mut self) {
        self.open = false;
        self.anim = LaunchpadAnim::Closed;
        self.query.clear();
        self.kbd_nav = false;
        self.selected = 0;
        self.page = 0;
        self.backdrop_rgb.clear();
        self.backdrop_rgb.shrink_to_fit();
    }

    pub fn close(&mut self) {
        if !self.open && !self.is_visible() {
            return;
        }
        if matches!(self.anim, LaunchpadAnim::Closing { .. }) {
            return;
        }
        self.open = false;
        self.query.clear();
        self.kbd_nav = false;
        if self.backdrop_rgb.is_empty() {
            self.close_immediate();
        } else {
            self.anim = LaunchpadAnim::Closing { start_ms: crate::theme::anim_start_ms() };
        }
    }

    pub fn open_from_canvas(&mut self, canvas: &Canvas) {
        self.screen_w = canvas.width;
        self.screen_h = canvas.height;
        self.query.clear();
        self.selected = 0;
        self.page = 0;
        self.kbd_nav = false;
        self.rebuild_filter();

        let bw = (canvas.width / 4).max(1);
        let bh = (canvas.height / 4).max(1);
        let mut small: Vec<(u8, u8, u8)> = Vec::with_capacity(bw * bh);

        // 4x4 downsample with box average
        for sy in 0..bh {
            let py0 = sy * 4;
            for sx in 0..bw {
                let px0 = sx * 4;
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut cnt = 0u32;
                for dy in 0..4 {
                    let py = py0 + dy;
                    if py >= canvas.height {
                        continue;
                    }
                    let row = py * canvas.width;
                    for dx in 0..4 {
                        let px = px0 + dx;
                        if px >= canvas.width {
                            continue;
                        }
                        let (r, g, b) = Color::from_pixel(canvas.pixels[row + px], canvas.format);
                        sr += r as u32;
                        sg += g as u32;
                        sb += b as u32;
                        cnt += 1;
                    }
                }
                let c = cnt.max(1);
                small.push(((sr / c) as u8, (sg / c) as u8, (sb / c) as u8));
            }
        }

        // 2-pass separable box blur (radius 3) + frosted dark tint
        let mut tmp = vec![(0u8, 0u8, 0u8); bw * bh];
        for y in 0..bh {
            let row = y * bw;
            for x in 0..bw {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut cnt = 0u32;
                let x0 = x.saturating_sub(3);
                let x1 = (x + 3).min(bw - 1);
                for kx in x0..=x1 {
                    let (r, g, b) = small[row + kx];
                    sr += r as u32;
                    sg += g as u32;
                    sb += b as u32;
                    cnt += 1;
                }
                tmp[row + x] = ((sr / cnt) as u8, (sg / cnt) as u8, (sb / cnt) as u8);
            }
        }

        for y in 0..bh {
            let row = y * bw;
            let y0 = y.saturating_sub(3);
            let y1 = (y + 3).min(bh - 1);
            for x in 0..bw {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut cnt = 0u32;
                for ky in y0..=y1 {
                    let (r, g, b) = tmp[ky * bw + x];
                    sr += r as u32;
                    sg += g as u32;
                    sb += b as u32;
                    cnt += 1;
                }
                // Dark frosted Launchpad veil (52% background + 48% deep slate)
                let rr = ((sr / cnt) * 48 + 12 * 52) / 100;
                let rg = ((sg / cnt) * 48 + 15 * 52) / 100;
                let rb = ((sb / cnt) * 48 + 26 * 52) / 100;
                small[row + x] = (rr as u8, rg as u8, rb as u8);
            }
        }

        self.backdrop_rgb = small;
        self.backdrop_w = bw;
        self.backdrop_h = bh;
        self.open = true;
        self.anim = LaunchpadAnim::Opening { start_ms: crate::theme::anim_start_ms() };
    }

    fn rebuild_filter(&mut self) {
        self.filtered.clear();
        let lang = prefs::language();
        let ql = self.query.trim().to_lowercase();
        for &app in &AppId::ALL {
            if !app.is_available() {
                continue;
            }
            if ql.is_empty()
                || app.title_for(lang).to_lowercase().contains(&ql)
                || app.title().to_lowercase().contains(&ql)
                || app.category_for(lang).to_lowercase().contains(&ql)
            {
                self.filtered.push(Item::App(app));
            }
        }
        for inst in crate::orp::installed_apps() {
            if ql.is_empty()
                || inst.name.to_lowercase().contains(&ql)
                || inst.id.to_lowercase().contains(&ql)
                || inst.category.to_lowercase().contains(&ql)
            {
                self.filtered.push(Item::App(AppId::Orp(inst.slot)));
            }
        }
        self.windows = winapps::list();
        for (i, w) in self.windows.iter().enumerate() {
            if ql.is_empty() || w.name.to_lowercase().contains(&ql) || "windows".contains(&ql) {
                self.filtered.push(Item::Windows(i));
            }
        }
        if self.selected >= self.filtered.len() {
            self.selected = 0;
        }
        let max_page = self.total_pages().saturating_sub(1);
        if self.page > max_page {
            self.page = max_page;
        }
    }

    /// Columns that fit across the screen (at least 1, at most `MAX_COLS`).
    fn cols(&self) -> i32 {
        ((self.screen_w as i32 - 24) / CELL_W).clamp(1, MAX_COLS)
    }

    /// Rows that fit between the search field and the page dots (at least 1, at most `MAX_ROWS`).
    fn rows(&self) -> i32 {
        let bottom = self.screen_h as i32 - 66; // page dots + hint live below this
        ((bottom - GRID_TOP) / CELL_H).clamp(1, MAX_ROWS)
    }

    fn per_page(&self) -> usize {
        (self.cols() * self.rows()) as usize
    }

    fn total_pages(&self) -> usize {
        self.filtered.len().max(1).div_ceil(self.per_page())
    }

    fn page_range(&self) -> (usize, usize) {
        let per = self.per_page();
        let start = (self.page * per).min(self.filtered.len());
        let end = (start + per).min(self.filtered.len());
        (start, end)
    }

    fn grid_origin(&self, screen_w: usize) -> i32 {
        (screen_w as i32 - self.cols() * CELL_W) / 2
    }

    fn search_rect(screen_w: usize) -> Rect {
        let sw = 300;
        Rect::new((screen_w as i32 - sw) / 2, 44, sw, 34)
    }

    fn cell_rect(&self, screen_w: usize, idx_in_page: usize) -> Rect {
        let gx = self.grid_origin(screen_w);
        let cols = self.cols();
        let col = (idx_in_page as i32) % cols;
        let row = (idx_in_page as i32) / cols;
        Rect::new(gx + col * CELL_W, GRID_TOP + row * CELL_H, CELL_W, CELL_H)
    }

    fn hovered_index(&self, screen_w: usize, mx: i32, my: i32) -> Option<usize> {
        let (start, end) = self.page_range();
        for i in start..end {
            let r = self.cell_rect(screen_w, i - start);
            let hit = Rect::new(r.x + 22, r.y + 6, r.w - 44, r.h - 16);
            if hit.contains(mx, my) {
                return Some(i);
            }
        }
        None
    }

    fn anim_progress_256(&self) -> u32 {
        let now = timer::uptime_ms();
        let ease_out = |ms: u64| -> u32 {
            let lin = ((ms.min(ANIM_MS) * 256) / ANIM_MS) as u32;
            let inv = 256 - lin;
            256 - ((inv * inv * inv) >> 16)
        };
        match self.anim {
            LaunchpadAnim::Closed => 0,
            LaunchpadAnim::Open => 256,
            LaunchpadAnim::Opening { start_ms } => ease_out(now.saturating_sub(start_ms)),
            LaunchpadAnim::Closing { start_ms } => 256 - ease_out(now.saturating_sub(start_ms)),
        }
    }

    pub fn render(&self, canvas: &mut Canvas, mx: i32, my: i32, blink_on: bool) {
        if !self.is_visible() {
            return;
        }
        let t_256 = self.anim_progress_256();
        let alpha = t_256.min(255) as u8;
        if alpha == 0 {
            return;
        }
        let lang = prefs::language();

        // Upscale frosted backdrop with smooth cubic fade over existing desktop pixels
        if self.backdrop_w > 1 && self.backdrop_h > 1 && self.backdrop_rgb.len() == self.backdrop_w * self.backdrop_h {
            let bw = self.backdrop_w;
            let bh = self.backdrop_h;
            let a = t_256.min(256);
            let inv_a = 256 - a;
            for py in 0..canvas.height {
                let sy0 = ((py * bh) / canvas.height).min(bh - 1);
                let row_dst = py * canvas.width;
                let row_src = sy0 * bw;
                for px in 0..canvas.width {
                    let sx0 = ((px * bw) / canvas.width).min(bw - 1);
                    let (r, g, b) = self.backdrop_rgb[row_src + sx0];
                    if a >= 256 {
                        canvas.pixels[row_dst + px] = Color::rgb(r, g, b).to_pixel(canvas.format);
                    } else {
                        let (dr, dg, db) = Color::from_pixel(canvas.pixels[row_dst + px], canvas.format);
                        let mr = ((dr as u32 * inv_a + r as u32 * a) >> 8) as u8;
                        let mg = ((dg as u32 * inv_a + g as u32 * a) >> 8) as u8;
                        let mb = ((db as u32 * inv_a + b as u32 * a) >> 8) as u8;
                        canvas.pixels[row_dst + px] = Color::rgb(mr, mg, mb).to_pixel(canvas.format);
                    }
                }
            }
        } else {
            canvas.fill_rect_alpha(0, 0, canvas.width as i32, canvas.height as i32, Color::rgba(10, 12, 22, ((225u16 * alpha as u16) / 255) as u8));
        }

        let sc_cx = canvas.width as i32 / 2;
        let sc_cy = canvas.height as i32 / 2;
        // Scale from 109% -> 100% smoothly in Apple Launchpad style
        let scale_256 = 256 + (((256 - t_256) * 24) >> 8) as i32;
        let map_pt = |px: i32, py: i32| -> (i32, i32) {
            (
                sc_cx + (((px - sc_cx) * scale_256) >> 8),
                sc_cy + (((py - sc_cy) * scale_256) >> 8),
            )
        };

        // Search pill
        let sr_raw = Self::search_rect(canvas.width);
        let (sx0, sy0) = map_pt(sr_raw.x, sr_raw.y);
        let sr = Rect::new(sx0, sy0, sr_raw.w, sr_raw.h);
        fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 11, Color::rgba(255, 255, 255, ((28u16 * alpha as u16) / 255) as u8));
        stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 11, Color::rgba(255, 255, 255, ((68u16 * alpha as u16) / 255) as u8));
        draw_search_icon(canvas, sr.x + 18, sr.y + 17, Color::rgba(255, 255, 255, ((200u16 * alpha as u16) / 255) as u8));

        if self.query.is_empty() {
            draw_text(
                canvas,
                sr.x + 36,
                sr.y + 8,
                i18n::tr(lang, "Buscar aplicaciones...", "Search apps...", "Cercar aplicacions..."),
                FontStyle::Ui14,
                Color::rgba(220, 226, 240, ((175u16 * alpha as u16) / 255) as u8),
            );
            if blink_on && alpha > 200 {
                canvas.fill_rect(sr.x + 36, sr.y + 8, 2, 18, Color::WHITE);
            }
        } else {
            draw_text_clipped(
                canvas,
                sr.x + 36,
                sr.y + 8,
                sr.w - 48,
                &self.query,
                FontStyle::Ui14Bold,
                Color::WHITE.with_alpha(alpha),
            );
            if blink_on && alpha > 200 {
                let qw = measure_text(&self.query, FontStyle::Ui14Bold).0.min(sr.w - 48);
                canvas.fill_rect(sr.x + 36 + qw + 1, sr.y + 8, 2, 18, Color::WHITE);
            }
        }

        if self.filtered.is_empty() {
            let msg = i18n::tr(
                lang,
                "No hay aplicaciones que coincidan con la búsqueda",
                "No applications match your search",
                "No hi ha aplicacions que coincideixin amb la cerca",
            );
            let (mw, _) = measure_text(msg, FontStyle::Ui14Bold);
            draw_text(
                canvas,
                (canvas.width as i32 - mw) / 2,
                canvas.height as i32 / 2 - 20,
                msg,
                FontStyle::Ui14Bold,
                Color::rgba(235, 240, 248, ((210u16 * alpha as u16) / 255) as u8),
            );
        }

        let hovered = if t_256 == 256 { self.hovered_index(canvas.width, mx, my) } else { None };
        let (start, end) = self.page_range();

        for i in start..end {
            let item = self.filtered[i];
            let cr_raw = self.cell_rect(canvas.width, i - start);
            let (cx0, cy0) = map_pt(cr_raw.x, cr_raw.y);
            let cr = Rect::new(cx0, cy0, cr_raw.w, cr_raw.h);
            let is_active = hovered == Some(i) || ((self.kbd_nav || !self.query.is_empty()) && self.selected == i);
            let lift = if is_active { 4 } else { 0 };

            if is_active {
                let hi_r = Rect::new(cr.x + 22, cr.y + 6, cr.w - 44, cr.h - 14);
                fill_rounded_rect(canvas, hi_r.x, hi_r.y, hi_r.w, hi_r.h, 16, Color::rgba(255, 255, 255, ((32u16 * alpha as u16) / 255) as u8));
                stroke_rounded_rect(canvas, hi_r.x, hi_r.y, hi_r.w, hi_r.h, 16, Color::rgba(255, 255, 255, ((72u16 * alpha as u16) / 255) as u8));
            }

            let ix = cr.x + (cr.w - 64) / 2;
            let iy = cr.y + 18 - lift;
            let (title, cat) = match item {
                Item::App(app) => {
                    if let AppId::Orp(slot) = app {
                        crate::orp::draw_installed_icon(canvas, slot, ix, iy, 64);
                    } else {
                        draw_app_icon_64(canvas, ix, iy, app.icon());
                    }
                    (app.title_string(lang), app.category_string(lang))
                }
                Item::Windows(n) => {
                    let w = &self.windows[n];
                    winapps::draw_icon(canvas, w, ix, iy, 64);
                    (w.name.clone(), String::from("Windows"))
                }
            };
            let (tw, _) = measure_text(&title, FontStyle::Ui14Bold);
            let tx = cr.x + (cr.w - tw) / 2;
            let ty = cr.y + 92 - lift / 2;
            draw_text_clipped(canvas, tx.max(cr.x + 6), ty + 1, cr.w - 12, &title, FontStyle::Ui14Bold, Color::rgba(0, 0, 0, ((145u16 * alpha as u16) / 255) as u8));
            draw_text_clipped(canvas, tx.max(cr.x + 6), ty, cr.w - 12, &title, FontStyle::Ui14Bold, Color::WHITE.with_alpha(alpha));

            let (cw, _) = measure_text(&cat, FontStyle::Ui12);
            let cx = cr.x + (cr.w - cw) / 2;
            draw_text_clipped(canvas, cx.max(cr.x + 6), ty + 20, cr.w - 12, &cat, FontStyle::Ui12, Color::rgba(216, 224, 240, ((175u16 * alpha as u16) / 255) as u8));
        }

        // Bottom page indicator dots & shortcut hint
        let cx_mid = canvas.width as i32 / 2;
        let dot_y = canvas.height as i32 - 58;
        let pages = self.total_pages();
        let span = (pages as i32 - 1) * 18;
        for p in 0..pages {
            let dx = cx_mid - span / 2 + (p as i32) * 18;
            let col = if p == self.page { Color::WHITE.with_alpha(alpha) } else { Color::rgba(255, 255, 255, ((85u16 * alpha as u16) / 255) as u8) };
            fill_circle_aa(canvas, dx, dot_y, if p == self.page { 4 } else { 3 }, col);
        }

        let hint = match lang {
            crate::i18n::Language::Es => format!("{} aplicaciones  •  F4 o Esc para cerrar", self.filtered.len()),
            crate::i18n::Language::En => format!("{} apps  •  F4 or Esc to close", self.filtered.len()),
            crate::i18n::Language::Ca => format!("{} aplicacions  •  F4 o Esc per tancar", self.filtered.len()),
        };
        let (hw, _) = measure_text(&hint, FontStyle::Ui12);
        draw_text(
            canvas,
            cx_mid - hw / 2,
            canvas.height as i32 - 42,
            &hint,
            FontStyle::Ui12,
            Color::rgba(214, 222, 238, ((170u16 * alpha as u16) / 255) as u8),
        );
    }

    /// App bajo el cursor (para empezar a arrastrarla a la Papelera), si el Launchpad está abierto.
    pub fn app_at(&self, screen_w: usize, mx: i32, my: i32) -> Option<AppId> {
        if !self.open {
            return None;
        }
        match self.filtered.get(self.hovered_index(screen_w, mx, my)?) {
            Some(Item::App(app)) => Some(*app),
            _ => None,
        }
    }

    fn open_item(&self, item: Item) -> AppAction {
        match item {
            Item::App(app) => AppAction::OpenApp(app),
            Item::Windows(n) => AppAction::OpenExeFile(self.windows[n].path.clone()),
        }
    }

    pub fn on_mouse_down(&mut self, screen_w: usize, mx: i32, my: i32) -> (bool, AppAction) {
        if !self.open {
            return (false, AppAction::None);
        }
        if Self::search_rect(screen_w).contains(mx, my) {
            return (true, AppAction::None);
        }
        let cx_mid = screen_w as i32 / 2;
        let pages = self.total_pages();
        let span = (pages as i32 - 1) * 18;
        for p in 0..pages {
            let dx = cx_mid - span / 2 + (p as i32) * 18;
            if (mx - dx).abs() <= 8 && (my - (self.screen_h as i32 - 58)).abs() <= 10 {
                self.page = p;
                return (true, AppAction::None);
            }
        }
        if let Some(idx) = self.hovered_index(screen_w, mx, my) {
            let action = self.open_item(self.filtered[idx]);
            self.close();
            return (true, action);
        }
        self.close();
        (true, AppAction::None)
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed || !self.open {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Escape | KeyCode::F4 => {
                self.close();
            }
            KeyCode::Enter => {
                if let Some(&item) = self.filtered.get(self.selected) {
                    self.close();
                    return self.open_item(item);
                }
            }
            KeyCode::Right => {
                self.kbd_nav = true;
                if self.selected + 1 < self.filtered.len() {
                    self.selected += 1;
                    self.page = self.selected / self.per_page();
                }
            }
            KeyCode::Left => {
                self.kbd_nav = true;
                self.selected = self.selected.saturating_sub(1);
                self.page = self.selected / self.per_page();
            }
            KeyCode::Down => {
                self.kbd_nav = true;
                let next = self.selected + self.cols() as usize;
                if next < self.filtered.len() {
                    self.selected = next;
                    self.page = self.selected / self.per_page();
                }
            }
            KeyCode::Up => {
                self.kbd_nav = true;
                self.selected = self.selected.saturating_sub(self.cols() as usize);
                self.page = self.selected / self.per_page();
            }
            KeyCode::PageDown => {
                let max_p = self.total_pages().saturating_sub(1);
                if self.page < max_p {
                    self.page += 1;
                    self.selected = self.page * self.per_page();
                }
            }
            KeyCode::PageUp => {
                if self.page > 0 {
                    self.page -= 1;
                    self.selected = self.page * self.per_page();
                }
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.rebuild_filter();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt => {
                if self.query.len() < 32 && !c.is_control() {
                    self.query.push(c);
                    self.rebuild_filter();
                }
            }
            _ => {}
        }
        AppAction::None
    }

    /// Vertical wheel (mouse) or vertical two-finger swipe: down = next page.
    pub fn on_scroll(&mut self, delta: i32) {
        self.swipe(delta);
    }

    /// Horizontal wheel / trackpad swipe: right = next page.
    pub fn on_scroll_x(&mut self, delta: i32) {
        self.swipe(delta);
    }

    /// Accumulates wheel deltas from mice and trackpads (which send many small events per
    /// gesture) and turns at most one page per gesture.
    fn swipe(&mut self, delta: i32) {
        if !self.open || delta == 0 {
            return;
        }
        let now = orbyt_kernel::timer::uptime_ms();
        if now.saturating_sub(self.swipe_last_ms) > 250 || (self.swipe_acc > 0) != (delta > 0) {
            self.swipe_acc = 0;
        }
        self.swipe_last_ms = now;
        self.swipe_acc += delta;
        if now < self.swipe_lock_until {
            return;
        }
        let dir = if self.swipe_acc >= 1 {
            1
        } else if self.swipe_acc <= -1 {
            -1
        } else {
            0
        };
        let max_p = self.total_pages().saturating_sub(1);
        let turned = if dir > 0 && self.page < max_p {
            self.page += 1;
            true
        } else if dir < 0 && self.page > 0 {
            self.page -= 1;
            true
        } else {
            false
        };
        if turned {
            self.selected = self.page * self.per_page();
            self.swipe_acc = 0;
            // one page per gesture: ignore the rest of this swipe's burst
            self.swipe_lock_until = now + 380;
        }
    }
}
