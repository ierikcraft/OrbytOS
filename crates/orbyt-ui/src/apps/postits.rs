use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, FontStyle};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_circle_subpixel, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist};

use crate::apps::{AppAction, AppContext};
use crate::theme::{Theme, ThemeMode};

const NOTES_PATH: &str = "/Users/orbyt/.postits.txt";
const SIDEBAR_W: i32 = 164;

#[derive(Clone, Copy)]
struct NotePalette {
    header: Color,
    body: Color,
    ink: Color,
}

const PALETTES: [NotePalette; 5] = [
    NotePalette { header: Color::rgb(250, 204, 21), body: Color::rgb(254, 243, 173), ink: Color::rgb(46, 36, 12) }, // Yellow
    NotePalette { header: Color::rgb(244, 114, 182), body: Color::rgb(252, 212, 232), ink: Color::rgb(58, 16, 40) }, // Pink
    NotePalette { header: Color::rgb(56, 189, 248), body: Color::rgb(206, 238, 254), ink: Color::rgb(12, 42, 62) }, // Blue
    NotePalette { header: Color::rgb(74, 222, 128), body: Color::rgb(212, 249, 224), ink: Color::rgb(14, 52, 28) }, // Green
    NotePalette { header: Color::rgb(192, 132, 252), body: Color::rgb(236, 218, 254), ink: Color::rgb(44, 18, 66) }, // Purple
];

struct PostIt {
    color_idx: usize,
    text: String,
}

pub struct PostItsApp {
    /// Whole note selected with Ctrl+A (copy/cut need a selection).
    select_all: bool,
    notes: Vec<PostIt>,
    active: usize,
    scroll_y: i32,
}

impl PostItsApp {
    pub fn new() -> Self {
        let mut notes = Self::load_notes();
        if notes.is_empty() {
            notes.push(PostIt {
                color_idx: 0,
                text: String::from("Ideas rápidas\n- Probar Post-its en OrbytOS\n- Cambiar color arriba\n- Ctrl+C / Ctrl+V activo"),
            });
            notes.push(PostIt {
                color_idx: 2,
                text: String::from("Lista del día\n• Revisar Fotos y LookIn\n• Abrir vídeos en Orbit"),
            });
            Self::save_notes(&notes);
        }
        Self {
            select_all: false,
            notes,
            active: 0,
            scroll_y: 0,
        }
    }

    fn load_notes() -> Vec<PostIt> {
        let Ok(raw) = fs::read_to_string(NOTES_PATH) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for chunk in raw.split("\n---POSTIT---\n") {
            if chunk.is_empty() {
                continue;
            }
            if let Some((hdr, body)) = chunk.split_once('\n') {
                let cidx = hdr.trim().parse::<usize>().unwrap_or(0) % PALETTES.len();
                out.push(PostIt {
                    color_idx: cidx,
                    text: String::from(body),
                });
            }
        }
        out
    }

    fn save_notes(notes: &[PostIt]) {
        let mut out = String::new();
        for (i, n) in notes.iter().enumerate() {
            if i > 0 {
                out.push_str("\n---POSTIT---\n");
            }
            out.push_str(&format!("{}\n{}", n.color_idx % PALETTES.len(), n.text));
        }
        let _ = fs::write_file(NOTES_PATH, out.as_bytes());
        persist::mark_dirty();
    }

    fn save(&self) {
        Self::save_notes(&self.notes);
    }

    fn preview_line(text: &str) -> String {
        let first = text.lines().next().unwrap_or("").trim();
        if first.is_empty() {
            String::from("Nota vacía")
        } else {
            String::from(first)
        }
    }

    pub fn has_selection(&self) -> bool {
        self.select_all
    }

    pub fn copy_to_clipboard(&self) {
        if !self.select_all {
            return;
        }
        if let Some(n) = self.notes.get(self.active) {
            if !n.text.is_empty() {
                crate::clipboard::set_text(&n.text);
            }
        }
    }

    pub fn cut_to_clipboard(&mut self) {
        if !self.select_all {
            return;
        }
        self.select_all = false;
        if let Some(n) = self.notes.get_mut(self.active) {
            if !n.text.is_empty() {
                crate::clipboard::set_text(&n.text);
                n.text.clear();
                self.save();
            }
        }
    }

    pub fn paste_from_clipboard(&mut self) {
        let clip = crate::clipboard::get_text();
        if clip.is_empty() {
            return;
        }
        let replace = core::mem::replace(&mut self.select_all, false);
        if let Some(n) = self.notes.get_mut(self.active) {
            if replace {
                n.text.clear();
            }
            for ch in clip.chars() {
                if ch == '\r' {
                    continue;
                }
                if ch == '\n' || !ch.is_control() {
                    n.text.push(ch);
                }
            }
            self.save();
        }
    }

    pub fn on_scroll(&mut self, delta: i32) {
        self.scroll_y = (self.scroll_y - delta * 24).max(0);
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        // Left sidebar
        canvas.fill_rect(rect.x, rect.y, SIDEBAR_W, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W, rect.y, 1, rect.h, theme.divider);

        let top_bar_h = 36;
        draw_text(canvas, rect.x + 12, rect.y + 10, "Post-its", FontStyle::Ui14Bold, theme.text_primary);
        let add_btn = Rect::new(rect.x + SIDEBAR_W - 34, rect.y + 7, 24, 22);
        fill_rounded_rect(canvas, add_btn.x, add_btn.y, add_btn.w, add_btn.h, 6, theme.accent);
        draw_text(canvas, add_btn.x + 8, add_btn.y + 3, "+", FontStyle::Ui14Bold, Color::WHITE);
        canvas.fill_rect(rect.x, rect.y + top_bar_h, SIDEBAR_W, 1, theme.divider);

        canvas.push_clip(Rect::new(rect.x, rect.y + top_bar_h + 1, SIDEBAR_W, (rect.h - top_bar_h - 1).max(0)));
        for (i, n) in self.notes.iter().enumerate() {
            let ry = rect.y + top_bar_h + 8 + i as i32 * 40;
            if ry > rect.bottom() {
                break;
            }
            let row_r = Rect::new(rect.x + 8, ry, SIDEBAR_W - 16, 34);
            let sel = i == self.active;
            let bg = if sel {
                theme.accent.with_alpha(48)
            } else if theme.mode == ThemeMode::Dark {
                Color::rgba(255, 255, 255, 8)
            } else {
                Color::rgba(0, 0, 0, 8)
            };
            fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, bg);
            if sel {
                stroke_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, theme.accent);
            }
            let pal = PALETTES[n.color_idx % PALETTES.len()];
            fill_circle_aa(canvas, row_r.x + 12, row_r.y + 17, 5, pal.header);
            draw_text_clipped(
                canvas,
                row_r.x + 24,
                row_r.y + 10,
                row_r.w - 44,
                &Self::preview_line(&n.text),
                FontStyle::Ui12,
                theme.text_primary,
            );
            if self.notes.len() > 1 {
                draw_text(canvas, row_r.right() - 15, row_r.y + 9, "x", FontStyle::Ui12, theme.text_muted);
            }
        }
        canvas.pop_clip();

        // Main colored Post-it sheet
        let sx = rect.x + SIDEBAR_W + 1;
        let sw = (rect.w - SIDEBAR_W - 1).max(80);
        let note = &self.notes[self.active.min(self.notes.len().saturating_sub(1))];
        let pal = PALETTES[note.color_idx % PALETTES.len()];

        // Top color header bar
        canvas.fill_rect(sx, rect.y, sw, 32, pal.header);
        for (i, p) in PALETTES.iter().enumerate() {
            let cx = sx + 18 + i as i32 * 24;
            let cy = rect.y + 16;
            fill_circle_aa(canvas, cx, cy, 7, p.body);
            if i == note.color_idx % PALETTES.len() {
                stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 9 * 16, 12, pal.ink);
            }
        }
        draw_text_clipped(
            canvas,
            sx + 145,
            rect.y + 9,
            (sw - 155).max(30),
            "Ctrl+C / X / V",
            FontStyle::Ui12,
            pal.ink.with_alpha(180),
        );

        // Sticky note body
        let body_r = Rect::new(sx, rect.y + 32, sw, (rect.h - 32).max(40));
        canvas.fill_rect(body_r.x, body_r.y, body_r.w, body_r.h, pal.body);

        // Subtle horizontal ruled lines
        for ly in (body_r.y + 28..body_r.bottom()).step_by(22) {
            canvas.fill_rect_alpha(body_r.x + 12, ly, body_r.w - 24, 1, pal.ink.with_alpha(26));
        }

        canvas.push_clip(body_r);
        let avail_chars = ((body_r.w - 28) / 8).max(16) as usize;
        let wrapped = wrap_lines(&note.text, avail_chars);
        let mut ty = body_r.y + 12 - self.scroll_y;
        let mut last_line_y = ty;
        let mut last_line_text = "";
        for line in &wrapped {
            last_line_y = ty;
            last_line_text = line.as_str();
            if ty + 20 >= body_r.y && ty < body_r.bottom() {
                if self.select_all {
                    let lw = orbyt_gfx::font::measure_text(line, FontStyle::Ui14).0.min(body_r.w - 28) + 4;
                    canvas.fill_rect_alpha(body_r.x + 12, ty - 1, lw, 20, Color::rgba(60, 120, 255, 80));
                }
                draw_text_clipped(canvas, body_r.x + 14, ty, body_r.w - 28, line, FontStyle::Ui14, pal.ink);
            }
            ty += 22;
        }
        if ctx.cursor_blink_on && last_line_y >= body_r.y - 4 && last_line_y < body_r.bottom() {
            let cw = orbyt_gfx::font::measure_text(last_line_text, FontStyle::Ui14).0.min(body_r.w - 30);
            canvas.fill_rect(body_r.x + 14 + cw + 1, last_line_y + 1, 2, 16, pal.ink);
        }
        canvas.pop_clip();
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if mx < rect.x + SIDEBAR_W {
            let add_btn = Rect::new(rect.x + SIDEBAR_W - 34, rect.y + 7, 24, 22);
            if add_btn.contains(mx, my) {
                let next_col = (self.notes.len()) % PALETTES.len();
                self.notes.push(PostIt {
                    color_idx: next_col,
                    text: String::new(),
                });
                self.active = self.notes.len() - 1;
                self.scroll_y = 0;
                self.save();
                return AppAction::None;
            }
            for i in 0..self.notes.len() {
                let ry = rect.y + 36 + 8 + i as i32 * 40;
                let row_r = Rect::new(rect.x + 8, ry, SIDEBAR_W - 16, 34);
                if row_r.contains(mx, my) {
                    if self.notes.len() > 1 && mx >= row_r.right() - 22 {
                        self.notes.remove(i);
                        if self.active >= self.notes.len() {
                            self.active = self.notes.len() - 1;
                        }
                        self.save();
                    } else {
                        self.active = i;
                        self.scroll_y = 0;
                    }
                    return AppAction::None;
                }
            }
            return AppAction::None;
        }

        let sx = rect.x + SIDEBAR_W + 1;
        if my >= rect.y && my < rect.y + 32 {
            for i in 0..PALETTES.len() {
                let cx = sx + 18 + i as i32 * 24;
                if (mx - cx).abs() <= 10 {
                    if let Some(n) = self.notes.get_mut(self.active) {
                        n.color_idx = i;
                        self.save();
                    }
                    return AppAction::None;
                }
            }
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if !(key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Char('a') | KeyCode::Char('A'))) {
            self.select_all = false;
        }
        if key.ctrl {
            match key.code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.select_all = self.notes.get(self.active).map(|n| !n.text.is_empty()).unwrap_or(false);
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
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    let next_col = self.notes.len() % PALETTES.len();
                    self.notes.push(PostIt {
                        color_idx: next_col,
                        text: String::new(),
                    });
                    self.active = self.notes.len() - 1;
                    self.scroll_y = 0;
                    self.save();
                    return AppAction::None;
                }
                _ => {}
            }
        }
        let Some(n) = self.notes.get_mut(self.active) else {
            return AppAction::None;
        };
        match key.code {
            KeyCode::Backspace => {
                n.text.pop();
                self.save();
            }
            KeyCode::Enter => {
                n.text.push('\n');
                self.save();
            }
            KeyCode::Tab => {
                n.text.push_str("  ");
                self.save();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                n.text.push(c);
                self.save();
            }
            _ => {}
        }
        AppAction::None
    }
}

fn wrap_lines(text: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        if raw.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for ch in raw.chars() {
            if cur.chars().count() >= max_chars {
                out.push(cur);
                cur = String::new();
            }
            cur.push(ch);
        }
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}
