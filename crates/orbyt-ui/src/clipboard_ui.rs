//! Global Clipboard History popup (`Ctrl+Shift+V`).

use alloc::format;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::fill_rounded_rect;
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::clipboard;
use crate::i18n;
use crate::osd;
use crate::prefs;
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};

pub struct ClipboardPopup {
    pub open: bool,
    selected: usize,
}

impl ClipboardPopup {
    pub fn new() -> Self {
        Self {
            open: false,
            selected: 0,
        }
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.selected = 0;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    fn bounds(screen_w: usize, screen_h: usize) -> Rect {
        let w = 448.min(screen_w as i32 - 32);
        let h = 392.min(screen_h as i32 - 80);
        Rect::new((screen_w as i32 - w) / 2, (screen_h as i32 - h) / 2, w, h)
    }

    fn clear_btn_rect(r: Rect) -> Rect {
        Rect::new(r.right() - 88, r.y + 12, 74, 24)
    }

    fn row_rect(r: Rect, vis_idx: usize) -> Rect {
        Rect::new(r.x + 12, r.y + 52 + vis_idx as i32 * 38, r.w - 24, 34)
    }

    pub fn on_key(&mut self, ke: KeyEvent) -> bool {
        if !self.open || !ke.pressed {
            return false;
        }
        let entries = clipboard::history();
        match ke.code {
            KeyCode::Escape => {
                self.open = false;
                true
            }
            KeyCode::Up => {
                if !entries.is_empty() && self.selected > 0 {
                    self.selected -= 1;
                }
                true
            }
            KeyCode::Down => {
                if self.selected + 1 < entries.len() {
                    self.selected += 1;
                }
                true
            }
            KeyCode::Enter => {
                if clipboard::select_history(self.selected).is_some() {
                    osd::show_clipboard("Elemento copiado del historial");
                }
                self.open = false;
                true
            }
            _ => true,
        }
    }

    pub fn on_mouse_down(&mut self, screen_w: usize, screen_h: usize, mx: i32, my: i32) -> bool {
        if !self.open {
            return false;
        }
        let r = Self::bounds(screen_w, screen_h);
        if !r.contains(mx, my) {
            self.open = false;
            return true;
        }
        if Self::clear_btn_rect(r).contains(mx, my) {
            clipboard::clear_history();
            self.selected = 0;
            osd::show_clipboard("Historial limpiado");
            return true;
        }
        let entries = clipboard::history();
        let max_vis = ((r.h - 86) / 38).max(1) as usize;
        for idx in 0..entries.len().min(max_vis) {
            if Self::row_rect(r, idx).contains(mx, my) {
                if clipboard::select_history(idx).is_some() {
                    osd::show_clipboard("Copiado al portapapeles");
                }
                self.open = false;
                return true;
            }
        }
        true
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
        if !self.open {
            return;
        }
        let r = Self::bounds(canvas.width, canvas.height);
        crate::glassui::panel(canvas, r, 20, theme);

        let lang = prefs::language();
        let entries = clipboard::history();
        let title = i18n::tr(lang, "Historial del Portapapeles", "Clipboard History", "Historial del Porta-retalls");
        draw_text(canvas, r.x + 16, r.y + 15, title, FontStyle::Ui14Bold, theme.text_primary);

        let cnt_s = format!("{}", entries.len());
        let (tw, _) = measure_text(title, FontStyle::Ui14Bold);
        widgets::draw_pill_badge(canvas, r.x + 24 + tw, r.y + 14, &cnt_s, theme.accent);

        let clear_r = Self::clear_btn_rect(r);
        let clear_lbl = i18n::tr(lang, "Limpiar", "Clear", "Neteja");
        widgets::draw_button(canvas, clear_r, clear_lbl, ButtonStyle::Secondary, clear_r.contains(mx, my), theme);

        canvas.fill_rect(r.x + 12, r.y + 44, r.w - 24, 1, theme.divider);

        if entries.is_empty() {
            let empty_msg = i18n::tr(
                lang,
                "No hay texto copiado todavía (usa Ctrl+C en cualquier app)",
                "Nothing copied yet (use Ctrl+C in any app)",
                "Encara no hi ha text copiat (usa Ctrl+C)",
            );
            let ew = measure_text(empty_msg, FontStyle::Ui12).0;
            draw_text_clipped(
                canvas,
                r.x + ((r.w - ew) / 2).max(16),
                r.y + r.h / 2 - 10,
                r.w - 32,
                empty_msg,
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else {
            let max_vis = ((r.h - 86) / 38).max(1) as usize;
            for (i, entry) in entries.iter().take(max_vis).enumerate() {
                let row_r = Self::row_rect(r, i);
                let active = i == self.selected || row_r.contains(mx, my);
                if active {
                    fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 8, theme.accent);
                } else {
                    widgets::draw_card(canvas, row_r, 8, theme);
                }
                let idx_s = format!("{}", i + 1);
                fill_rounded_rect(
                    canvas,
                    row_r.x + 8,
                    row_r.y + 7,
                    20,
                    20,
                    5,
                    if active { Color::rgba(255, 255, 255, 48) } else { theme.surface_elevated },
                );
                let iw = measure_text(&idx_s, FontStyle::Ui12).0;
                draw_text(
                    canvas,
                    row_r.x + 8 + (20 - iw) / 2,
                    row_r.y + 10,
                    &idx_s,
                    FontStyle::Ui12,
                    if active { Color::WHITE } else { theme.text_secondary },
                );

                let single_line = entry.text.replace('\n', " ↵ ").replace('\r', "");
                let tw_max = (row_r.w - 94).max(80);
                draw_text_clipped(
                    canvas,
                    row_r.x + 36,
                    row_r.y + 9,
                    tw_max,
                    &single_line,
                    FontStyle::Ui14,
                    if active { Color::WHITE } else { theme.text_primary },
                );
                let time_w = measure_text(&entry.time, FontStyle::Ui12).0;
                draw_text(
                    canvas,
                    row_r.right() - time_w - 10,
                    row_r.y + 10,
                    &entry.time,
                    FontStyle::Ui12,
                    if active { Color::rgba(255, 255, 255, 210) } else { theme.text_muted },
                );
            }
        }

        let hint = i18n::tr(
            lang,
            "↑↓ Navegar  •  ↵ Copiar al portapapeles  •  Esc Cerrar",
            "↑↓ Navigate  •  ↵ Copy to clipboard  •  Esc Close",
            "↑↓ Navega  •  ↵ Copia al porta-retalls  •  Esc Tanca",
        );
        let hw = measure_text(hint, FontStyle::Ui12).0;
        draw_text_clipped(
            canvas,
            r.x + ((r.w - hw) / 2).max(12),
            r.bottom() - 24,
            r.w - 24,
            hint,
            FontStyle::Ui12,
            theme.text_muted,
        );
    }
}
