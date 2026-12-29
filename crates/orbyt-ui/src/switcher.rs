//! Visual App Switcher (`Alt+Tab`) and Mission Control (`F9`) window overview.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::draw_app_icon_64;
use orbyt_gfx::shapes::{
    draw_inner_specular_rim, draw_window_shadow, fill_circle_aa, fill_rounded_rect,
    stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::AppId;
use crate::i18n;
use crate::prefs;
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};
use crate::wm::WindowManager;

pub struct AppSwitcher {
    pub open: bool,
    selected: usize,
    items: Vec<(u32, AppId, String, bool)>,
}

impl AppSwitcher {
    pub fn new() -> Self {
        Self {
            open: false,
            selected: 0,
            items: Vec::new(),
        }
    }

    pub fn open_or_next(&mut self, wm: &WindowManager) {
        if !self.open {
            let list = wm.window_summaries();
            if list.is_empty() {
                return;
            }
            self.selected = if list.len() >= 2 { 1 } else { 0 };
            self.items = list;
            self.open = true;
        } else if !self.items.is_empty() {
            self.selected = (self.selected + 1) % self.items.len();
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.items.clear();
    }

    fn bounds(&self, screen_w: usize, screen_h: usize) -> Rect {
        let count = self.items.len().max(1).min(8) as i32;
        let w = (count * 94 + 32).min(screen_w as i32 - 32);
        let h = 128;
        Rect::new((screen_w as i32 - w) / 2, (screen_h as i32 - h) / 2, w, h)
    }

    fn slot_rect(&self, r: Rect, idx: usize) -> Rect {
        Rect::new(r.x + 16 + idx as i32 * 94, r.y + 16, 86, 94)
    }

    pub fn on_key(&mut self, ke: KeyEvent, wm: &mut WindowManager) -> bool {
        if !self.open || !ke.pressed {
            return false;
        }
        match ke.code {
            KeyCode::Tab | KeyCode::Right => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + 1) % self.items.len();
                }
                true
            }
            KeyCode::Left => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + self.items.len() - 1) % self.items.len();
                }
                true
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(&(wid, _, _, _)) = self.items.get(self.selected) {
                    wm.focus_window_by_id(wid);
                }
                self.close();
                true
            }
            KeyCode::Escape => {
                self.close();
                true
            }
            _ => {
                // Any other key commits selection and dismisses switcher.
                if let Some(&(wid, _, _, _)) = self.items.get(self.selected) {
                    wm.focus_window_by_id(wid);
                }
                self.close();
                false
            }
        }
    }

    pub fn on_mouse_down(&mut self, screen_w: usize, screen_h: usize, mx: i32, my: i32, wm: &mut WindowManager) -> bool {
        if !self.open {
            return false;
        }
        let r = self.bounds(screen_w, screen_h);
        if !r.contains(mx, my) {
            self.close();
            return true;
        }
        for idx in 0..self.items.len().min(8) {
            if self.slot_rect(r, idx).contains(mx, my) {
                let wid = self.items[idx].0;
                wm.focus_window_by_id(wid);
                self.close();
                return true;
            }
        }
        true
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
        if !self.open || self.items.is_empty() {
            return;
        }
        let r = self.bounds(canvas.width, canvas.height);
        crate::glassui::panel(canvas, r, 26, theme);

        for (i, &(_, app_id, ref title, minimized)) in self.items.iter().take(8).enumerate() {
            let sr = self.slot_rect(r, i);
            let active = i == self.selected || sr.contains(mx, my);
            if active {
                fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 12, theme.accent.with_alpha(64));
                stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 12, theme.accent);
            }
            let ix = sr.x + (sr.w - 64) / 2;
            let iy = sr.y + 6;
            if let AppId::Orp(slot) = app_id {
                crate::orp::draw_installed_icon(canvas, slot, ix, iy, 64);
            } else {
                draw_app_icon_64(canvas, ix, iy, app_id.icon());
            }
            if minimized {
                fill_circle_aa(canvas, sr.right() - 12, sr.y + 12, 5, theme.warning);
            }
            let (tw, _) = measure_text(title, FontStyle::Ui12);
            let tx = sr.x + ((sr.w - tw) / 2).max(4);
            draw_text_clipped(
                canvas,
                tx,
                sr.y + 74,
                sr.w - 8,
                title,
                FontStyle::Ui12,
                if active { Color::WHITE } else { theme.text_secondary },
            );
        }
    }
}

pub struct MissionControl {
    pub open: bool,
    selected: usize,
    items: Vec<(u32, AppId, String, bool)>,
}

impl MissionControl {
    pub fn new() -> Self {
        Self {
            open: false,
            selected: 0,
            items: Vec::new(),
        }
    }

    pub fn toggle(&mut self, wm: &WindowManager) {
        self.open = !self.open;
        if self.open {
            self.items = wm.window_summaries();
            self.selected = 0;
        } else {
            self.items.clear();
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.items.clear();
    }

    fn show_desktop_rect(screen_w: usize) -> Rect {
        Rect::new(screen_w as i32 - 172, 26, 148, 30)
    }

    fn card_rect(&self, screen_w: usize, screen_h: usize, idx: usize) -> Rect {
        let cols = if screen_w >= 1100 { 4 } else { 3 };
        let card_w = 240;
        let card_h = 156;
        let gap = 20;
        let total_w = cols * card_w + (cols - 1) * gap;
        let start_x = ((screen_w as i32 - total_w) / 2).max(20);
        let start_y = (screen_h as i32 / 5).max(86);
        let row = (idx as i32) / cols;
        let col = (idx as i32) % cols;
        Rect::new(start_x + col * (card_w + gap), start_y + row * (card_h + gap), card_w, card_h)
    }

    fn close_btn_rect(card: Rect) -> Rect {
        Rect::new(card.right() - 28, card.y + 6, 20, 20)
    }

    pub fn on_key(&mut self, ke: KeyEvent, wm: &mut WindowManager) -> bool {
        if !self.open || !ke.pressed {
            return false;
        }
        match ke.code {
            KeyCode::Escape | KeyCode::F9 => {
                self.close();
                true
            }
            KeyCode::Right => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + 1) % self.items.len();
                }
                true
            }
            KeyCode::Left => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + self.items.len() - 1) % self.items.len();
                }
                true
            }
            KeyCode::Enter => {
                if let Some(&(wid, _, _, _)) = self.items.get(self.selected) {
                    wm.focus_window_by_id(wid);
                }
                self.close();
                true
            }
            _ => true,
        }
    }

    pub fn on_mouse_down(&mut self, screen_w: usize, screen_h: usize, mx: i32, my: i32, wm: &mut WindowManager) -> bool {
        if !self.open {
            return false;
        }
        if Self::show_desktop_rect(screen_w).contains(mx, my) {
            wm.minimize_all();
            self.close();
            return true;
        }
        for idx in 0..self.items.len() {
            let cr = self.card_rect(screen_w, screen_h, idx);
            if Self::close_btn_rect(cr).contains(mx, my) {
                let wid = self.items[idx].0;
                wm.close_window(wid);
                self.items = wm.window_summaries();
                if self.selected >= self.items.len() {
                    self.selected = self.items.len().saturating_sub(1);
                }
                return true;
            }
            if cr.contains(mx, my) {
                let wid = self.items[idx].0;
                wm.focus_window_by_id(wid);
                self.close();
                return true;
            }
        }
        self.close();
        true
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
        if !self.open {
            return;
        }
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        if widgets::blur_allowed() {
            canvas.blur_rect_glass(0, 0, w, h);
        }
        canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(8, 10, 18, 165));

        let lang = prefs::language();
        let header = format!(
            "{} ({})",
            i18n::tr(lang, "Mission Control — Ventanas abiertas", "Mission Control — Open Windows", "Mission Control — Finestres obertes"),
            self.items.len()
        );
        draw_text(canvas, 28, 30, &header, FontStyle::Ui14Bold, Color::WHITE);

        let sd_r = Self::show_desktop_rect(canvas.width);
        let sd_lbl = i18n::tr(lang, "Mostrar escritorio", "Show Desktop", "Mostra l'escriptori");
        widgets::draw_button(canvas, sd_r, sd_lbl, ButtonStyle::Secondary, sd_r.contains(mx, my), theme);

        if self.items.is_empty() {
            let msg = i18n::tr(lang, "No hay ventanas abiertas", "No open windows", "No hi ha finestres obertes");
            let mw = measure_text(msg, FontStyle::Ui14).0;
            draw_text(canvas, (w - mw) / 2, h / 2 - 10, msg, FontStyle::Ui14, Color::rgba(255, 255, 255, 180));
            return;
        }

        for (i, &(_, app_id, ref title, minimized)) in self.items.iter().enumerate() {
            let cr = self.card_rect(canvas.width, canvas.height, i);
            let hovered = cr.contains(mx, my);
            let selected = i == self.selected;
            draw_window_shadow(canvas, cr.x, cr.y, cr.w, cr.h, 12, hovered || selected);
            fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 12, theme.window_bg);
            fill_rounded_rect(canvas, cr.x, cr.y, cr.w, 30, 12, theme.titlebar_top);
            canvas.fill_rect(cr.x + 1, cr.y + 30, cr.w - 2, 1, theme.divider);

            // Mini traffic dots
            fill_circle_aa(canvas, cr.x + 14, cr.y + 15, 4, theme.traffic_close);
            fill_circle_aa(canvas, cr.x + 26, cr.y + 15, 4, theme.traffic_min);
            fill_circle_aa(canvas, cr.x + 38, cr.y + 15, 4, theme.traffic_max);

            let close_r = Self::close_btn_rect(cr);
            let c_hov = close_r.contains(mx, my);
            fill_rounded_rect(
                canvas,
                close_r.x,
                close_r.y,
                close_r.w,
                close_r.h,
                6,
                if c_hov { theme.danger } else { theme.surface_elevated },
            );
            draw_text(
                canvas,
                close_r.x + 6,
                close_r.y + 2,
                "×",
                FontStyle::Ui14,
                if c_hov { Color::WHITE } else { theme.text_secondary },
            );

            // App icon & label
            let ix = cr.x + (cr.w - 64) / 2;
            let iy = cr.y + 42;
            if let AppId::Orp(slot) = app_id {
                crate::orp::draw_installed_icon(canvas, slot, ix, iy, 64);
            } else {
                draw_app_icon_64(canvas, ix, iy, app_id.icon());
            }

            let (tw, _) = measure_text(title, FontStyle::Ui14Bold);
            draw_text_clipped(
                canvas,
                cr.x + ((cr.w - tw) / 2).max(12),
                cr.y + 114,
                cr.w - 24,
                title,
                FontStyle::Ui14Bold,
                theme.text_primary,
            );

            let badge = if minimized {
                i18n::tr(lang, "Minimizada", "Minimized", "Minimitzada")
            } else {
                i18n::tr(lang, "Activa", "Active", "Activa")
            };
            let bw = measure_text(badge, FontStyle::Ui12).0 + 14;
            widgets::draw_pill_badge(
                canvas,
                cr.x + (cr.w - bw) / 2,
                cr.y + 133,
                badge,
                if minimized { theme.warning } else { theme.success },
            );

            stroke_rounded_rect(
                canvas,
                cr.x,
                cr.y,
                cr.w,
                cr.h,
                12,
                if hovered || selected { theme.accent } else { theme.window_border },
            );
        }
    }
}
