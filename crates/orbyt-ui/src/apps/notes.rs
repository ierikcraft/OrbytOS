use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::{AppAction, AppContext};
use crate::theme::Theme;

pub struct NotesApp {
    files: Vec<String>,
    active_path: String,
    lines: Vec<String>,
    cursor_line: usize,
    cursor_col: usize,
    scroll_line: usize,
    dirty: bool,
    status_msg: String,
    note_seq: u32,
    /// Selection anchor (line, col); the selection runs from here to the cursor.
    sel_anchor: Option<(usize, usize)>,
    mouse_selecting: bool,
}

impl NotesApp {
    pub fn new(initial_file: Option<&str>) -> Self {
        let mut app = Self {
            files: Vec::new(),
            active_path: String::from("/Users/orbyt/Notes/Nota_1.md"),
            lines: Vec::new(),
            cursor_line: 0,
            cursor_col: 0,
            scroll_line: 0,
            dirty: false,
            status_msg: String::from("Sin guardar"),
            note_seq: 1,
            sel_anchor: None,
            mouse_selecting: false,
        };
        app.refresh_list();
        if let Some(path) = initial_file {
            app.open_file(path);
        } else if let Some(first) = app.files.first().cloned() {
            app.open_file(&first);
        } else {
            app.lines.push(String::new());
        }
        app
    }

    pub fn refresh_list(&mut self) {
        let mut list = Vec::new();
        if let Ok(entries) = fs::list_dir("/Users/orbyt/Notes") {
            for e in entries {
                if !e.is_dir {
                    list.push(format!("/Users/orbyt/Notes/{}", e.name));
                }
            }
        }
        if !list.contains(&self.active_path) && fs::exists(&self.active_path) && !fs::is_dir(&self.active_path) {
            list.push(self.active_path.clone());
        }
        self.files = list;
    }

    fn is_read_only(&self) -> bool {
        fs::is_system_path(&self.active_path)
    }

    pub fn open_file(&mut self, path: &str) {
        let norm = fs::normalize_path("/", path);
        let text = fs::read_to_string(&norm).unwrap_or_default();
        self.active_path = norm;
        self.lines = text.split('\n').map(|s| s.trim_end_matches('\r').to_string()).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.scroll_line = 0;
        self.sel_anchor = None;
        self.dirty = false;
        self.status_msg = if self.is_read_only() {
            String::from("Solo lectura (/System protegido)")
        } else {
            String::from("Listo")
        };
        self.refresh_list();
    }

    pub fn save(&mut self) {
        if self.is_read_only() {
            self.status_msg = String::from("Solo lectura: /System no se puede modificar");
            return;
        }
        let content = self.lines.join("\n");
        match fs::write_file(&self.active_path, content.as_bytes()) {
            Ok(()) => {
                self.dirty = false;
                self.status_msg = String::from("Guardado");
                self.refresh_list();
            }
            Err(e) => {
                self.status_msg = String::from(e);
            }
        }
    }

    /// Ordered selection ((line, col), (line, col)), or None when nothing is selected.
    fn sel_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let a = self.sel_anchor?;
        let b = (self.cursor_line, self.cursor_col);
        if a == b {
            return None;
        }
        Some(if a < b { (a, b) } else { (b, a) })
    }

    pub fn has_selection(&self) -> bool {
        self.sel_range().is_some()
    }

    fn selected_text(&self) -> Option<String> {
        let ((l0, c0), (l1, c1)) = self.sel_range()?;
        let mut out = String::new();
        for l in l0..=l1.min(self.lines.len().saturating_sub(1)) {
            let line = &self.lines[l];
            let a = if l == l0 { Self::char_byte_idx(line, c0) } else { 0 };
            let b = if l == l1 { Self::char_byte_idx(line, c1) } else { line.len() };
            if a < b {
                out.push_str(&line[a..b]);
            }
            if l != l1 {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// Removes the selected text and leaves the cursor at its start.
    fn delete_selection(&mut self) -> bool {
        let Some(((l0, c0), (l1, c1))) = self.sel_range() else {
            self.sel_anchor = None;
            return false;
        };
        let tail = {
            let last = &self.lines[l1];
            String::from(&last[Self::char_byte_idx(last, c1)..])
        };
        let head_b = Self::char_byte_idx(&self.lines[l0], c0);
        self.lines[l0].truncate(head_b);
        self.lines[l0].push_str(&tail);
        if l1 > l0 {
            self.lines.drain(l0 + 1..=l1);
        }
        self.cursor_line = l0;
        self.cursor_col = c0;
        self.sel_anchor = None;
        self.dirty = true;
        true
    }

    pub fn copy_to_clipboard(&mut self) {
        match self.selected_text() {
            Some(txt) => {
                crate::clipboard::set_text(&txt);
                self.status_msg = format!("Copiado ({} caracteres)", txt.chars().count());
            }
            None => self.status_msg = String::from("Selecciona texto para copiar (Mayús+flechas, arrastrar o Ctrl+A)"),
        }
    }

    pub fn cut_to_clipboard(&mut self) {
        if self.is_read_only() {
            self.status_msg = String::from("Solo lectura (/System protegido)");
            return;
        }
        match self.selected_text() {
            Some(txt) => {
                crate::clipboard::set_text(&txt);
                self.delete_selection();
                self.status_msg = String::from("Cortado");
            }
            None => self.status_msg = String::from("Selecciona texto para cortar"),
        }
    }

    pub fn paste_from_clipboard(&mut self) {
        if self.is_read_only() {
            self.status_msg = String::from("Solo lectura (/System protegido)");
            return;
        }
        if !crate::clipboard::has_text() {
            self.status_msg = String::from("El portapapeles está vacío: copia primero un texto seleccionado");
            return;
        }
        let clip = crate::clipboard::get_text();
        if clip.is_empty() {
            return;
        }
        self.delete_selection();
        for ch in clip.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                let cur = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(cur, self.cursor_col);
                let tail = cur.split_off(idx);
                self.cursor_line += 1;
                self.lines.insert(self.cursor_line, tail);
                self.cursor_col = 0;
            } else {
                let line = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(line, self.cursor_col);
                line.insert(idx, ch);
                self.cursor_col += 1;
            }
        }
        self.dirty = true;
        self.status_msg = String::from("Pegado");
    }

    fn hit_pos(&self, rect: Rect, mx: i32, my: i32) -> (usize, usize) {
        let ed_x = rect.x + 152 + 1;
        let text_y = rect.y + 38 + 14;
        let line_h = FontStyle::Mono14.line_height() + 4;
        let row = if my < text_y { self.scroll_line.saturating_sub(1) } else { ((my - text_y) / line_h) as usize + self.scroll_line };
        let line_i = row.min(self.lines.len().saturating_sub(1));
        let char_w = measure_text("M", FontStyle::Mono14).0.max(7);
        let rel_x = (mx - (ed_x + 14)).max(0);
        let col = ((rel_x + char_w / 2) / char_w) as usize;
        (line_i, col.min(Self::line_char_len(&self.lines[line_i])))
    }

    pub fn on_mouse_drag(&mut self, rect: Rect, mx: i32, my: i32) -> bool {
        if !self.mouse_selecting {
            return false;
        }
        let text_y = rect.y + 38 + 14;
        if my < text_y && self.scroll_line > 0 {
            self.scroll_line -= 1;
        } else if my > rect.bottom() - 30 && self.scroll_line + 1 < self.lines.len() {
            self.scroll_line += 1;
        }
        let (l, c) = self.hit_pos(rect, mx, my);
        self.cursor_line = l;
        self.cursor_col = c;
        true
    }

    pub fn on_mouse_up(&mut self) {
        self.mouse_selecting = false;
        if self.sel_range().is_none() {
            self.sel_anchor = None;
        }
    }

    fn create_new_note(&mut self) {
        loop {
            let candidate = format!("/Users/orbyt/Notes/Nota_{}.md", self.note_seq);
            self.note_seq += 1;
            if !fs::exists(&candidate) {
                let _ = fs::write_file(&candidate, b"");
                self.open_file(&candidate);
                break;
            }
        }
    }

    fn char_byte_idx(line: &str, char_idx: usize) -> usize {
        line.char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(line.len())
    }

    fn line_char_len(line: &str) -> usize {
        line.chars().count()
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let sidebar_w = 152;
        canvas.fill_rect(rect.x, rect.y, sidebar_w, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + sidebar_w, rect.y, 1, rect.h, theme.divider);
        canvas.fill_rect(
            rect.x + sidebar_w + 1,
            rect.y,
            rect.w - sidebar_w - 1,
            rect.h,
            theme.window_bg,
        );

        // "+ Nueva nota" pill button
        let new_btn_w = sidebar_w - 24;
        fill_rounded_rect(canvas, rect.x + 12, rect.y + 12, new_btn_w, 28, 7, theme.accent);
        let new_lbl = "+ Nueva nota";
        let (nlw, _) = measure_text(new_lbl, FontStyle::Ui12);
        draw_text(
            canvas,
            rect.x + 12 + (new_btn_w - nlw) / 2,
            rect.y + 18,
            new_lbl,
            FontStyle::Ui12,
            Color::WHITE,
        );

        if self.files.is_empty() {
            draw_text(canvas, rect.x + 16, rect.y + 54, "Sin notas", FontStyle::Ui12, theme.text_muted);
        }
        for (i, path) in self.files.iter().enumerate() {
            let iy = rect.y + 50 + i as i32 * 30;
            if iy + 28 > rect.bottom() {
                break;
            }
            let selected = path == &self.active_path;
            if selected {
                fill_rounded_rect(
                    canvas,
                    rect.x + 8,
                    iy,
                    sidebar_w - 16,
                    26,
                    6,
                    theme.accent.with_alpha(45),
                );
            }
            let label = path.rsplit('/').next().unwrap_or(path);
            draw_text_clipped(
                canvas,
                rect.x + 16,
                iy + 5,
                sidebar_w - 32,
                label,
                FontStyle::Ui14,
                if selected { theme.accent } else { theme.text_primary },
            );
        }

        // Right editor header
        let ed_x = rect.x + sidebar_w + 1;
        let ed_w = rect.w - sidebar_w - 1;
        let hdr_h = 38;
        canvas.fill_rect(ed_x, rect.y + hdr_h, ed_w, 1, theme.divider);

        let save_w = 88;
        let save_x = ed_x + ed_w - save_w - 12;
        fill_rounded_rect(
            canvas,
            save_x,
            rect.y + 7,
            save_w,
            24,
            6,
            if self.dirty { theme.accent } else { theme.surface_elevated },
        );
        let save_lbl = "Guardar";
        let (slw, _) = measure_text(save_lbl, FontStyle::Ui12);
        draw_text(
            canvas,
            save_x + (save_w - slw) / 2,
            rect.y + 12,
            save_lbl,
            FontStyle::Ui12,
            if self.dirty { Color::WHITE } else { theme.text_primary },
        );

        let name = self.active_path.rsplit('/').next().unwrap_or(&self.active_path);
        draw_text_clipped(
            canvas,
            ed_x + 16,
            rect.y + 10,
            (save_x - ed_x - 36).max(40),
            name,
            FontStyle::Ui14Bold,
            theme.text_primary,
        );
        if self.dirty {
            fill_circle_aa(canvas, save_x - 14, rect.y + 19, 4, Color::rgb(245, 166, 35));
        }

        // Editor body (scrollable monospace lines)
        let pad_x = 14;
        let text_y = rect.y + hdr_h + 14;
        let line_h = FontStyle::Mono14.line_height() + 4;
        let visible_lines = ((rect.bottom() - text_y - 28) / line_h).max(1) as usize;

        let sel = self.sel_range();
        canvas.push_clip(Rect::new(ed_x, rect.y + hdr_h + 1, ed_w, rect.h - hdr_h - 24));
        for (vis_idx, line_idx) in (self.scroll_line..self.lines.len()).take(visible_lines).enumerate() {
            let py = text_y + vis_idx as i32 * line_h;
            let line = &self.lines[line_idx];
            if let Some(((l0, c0), (l1, c1))) = sel {
                if line_idx >= l0 && line_idx <= l1 {
                    let a = if line_idx == l0 { Self::char_byte_idx(line, c0) } else { 0 };
                    let b = if line_idx == l1 { Self::char_byte_idx(line, c1) } else { line.len() };
                    let x0 = measure_text(&line[..a], FontStyle::Mono14).0;
                    let mut x1 = measure_text(&line[..b], FontStyle::Mono14).0;
                    if line_idx != l1 {
                        x1 += 7;
                    }
                    if x1 > x0 {
                        canvas.fill_rect(ed_x + pad_x + x0, py - 1, x1 - x0, line_h - 2, theme.accent.with_alpha(70));
                    }
                }
            }
            draw_text(canvas, ed_x + pad_x, py, line, FontStyle::Mono14, theme.text_primary);

            if line_idx == self.cursor_line && ctx.cursor_blink_on {
                let b_idx = Self::char_byte_idx(line, self.cursor_col);
                let prefix = &line[..b_idx];
                let (pw, _) = measure_text(prefix, FontStyle::Mono14);
                canvas.fill_rect(ed_x + pad_x + pw, py, 2, line_h - 4, theme.accent);
            }
        }
        canvas.pop_clip();

        // Status footer
        let foot_y = rect.bottom() - 22;
        canvas.fill_rect(ed_x, foot_y - 1, ed_w, 1, theme.divider);
        let status = format!(
            "Ln {}, Col {}   •   {}   •   Ctrl+S para guardar",
            self.cursor_line + 1,
            self.cursor_col + 1,
            self.status_msg
        );
        draw_text_clipped(canvas, ed_x + 14, foot_y + 3, ed_w - 28, &status, FontStyle::Ui12, theme.text_muted);
        let _ = stroke_rounded_rect;
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let sidebar_w = 152;
        if mx < rect.x + sidebar_w {
            if my >= rect.y + 12 && my < rect.y + 40 {
                self.create_new_note();
                return AppAction::None;
            }
            for (i, path) in self.files.clone().iter().enumerate() {
                let iy = rect.y + 50 + i as i32 * 30;
                if my >= iy && my < iy + 26 {
                    self.open_file(path);
                    return AppAction::None;
                }
            }
            return AppAction::None;
        }

        let ed_x = rect.x + sidebar_w + 1;
        let ed_w = rect.w - sidebar_w - 1;
        let save_w = 88;
        let save_x = ed_x + ed_w - save_w - 12;
        if mx >= save_x && mx < save_x + save_w && my >= rect.y + 7 && my < rect.y + 31 {
            self.save();
            return AppAction::None;
        }

        // Click inside editor text to move caret
        let text_y = rect.y + 38 + 14;
        let line_h = FontStyle::Mono14.line_height() + 4;
        let _ = line_h;
        if my >= text_y {
            let (l, c) = self.hit_pos(rect, mx, my);
            self.cursor_line = l;
            self.cursor_col = c;
            self.sel_anchor = Some((l, c));
            self.mouse_selecting = true;
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }

        if key.ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            self.save();
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('a') | KeyCode::Char('A')) {
            self.sel_anchor = Some((0, 0));
            self.cursor_line = self.lines.len().saturating_sub(1);
            self.cursor_col = Self::line_char_len(&self.lines[self.cursor_line]);
            self.status_msg = String::from("Todo seleccionado");
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            self.copy_to_clipboard();
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('x') | KeyCode::Char('X')) {
            self.cut_to_clipboard();
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
            self.paste_from_clipboard();
            return AppAction::None;
        }

        let nav = matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End);
        if nav {
            if key.shift {
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some((self.cursor_line, self.cursor_col));
                }
            } else if let Some(((l0, c0), (l1, c1))) = self.sel_range() {
                // collapse selection like other editors
                self.sel_anchor = None;
                match key.code {
                    KeyCode::Left => {
                        self.cursor_line = l0;
                        self.cursor_col = c0;
                        return AppAction::None;
                    }
                    KeyCode::Right => {
                        self.cursor_line = l1;
                        self.cursor_col = c1;
                        return AppAction::None;
                    }
                    _ => {}
                }
            } else {
                self.sel_anchor = None;
            }
        } else if !self.is_read_only() && !key.ctrl && matches!(key.code, KeyCode::Char(_) | KeyCode::Tab | KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete) {
            // typing replaces the selection; Backspace/Delete just remove it
            if self.delete_selection() && matches!(key.code, KeyCode::Backspace | KeyCode::Delete) {
                return AppAction::None;
            }
        }

        if self.is_read_only() {
            match key.code {
                KeyCode::Left => {
                    if self.cursor_col > 0 {
                        self.cursor_col -= 1;
                    } else if self.cursor_line > 0 {
                        self.cursor_line -= 1;
                        self.cursor_col = Self::line_char_len(&self.lines[self.cursor_line]);
                    }
                }
                KeyCode::Right => {
                    let len = Self::line_char_len(&self.lines[self.cursor_line]);
                    if self.cursor_col < len {
                        self.cursor_col += 1;
                    } else if self.cursor_line + 1 < self.lines.len() {
                        self.cursor_line += 1;
                        self.cursor_col = 0;
                    }
                }
                KeyCode::Up => {
                    if self.cursor_line > 0 {
                        self.cursor_line -= 1;
                        let len = Self::line_char_len(&self.lines[self.cursor_line]);
                        self.cursor_col = self.cursor_col.min(len);
                    }
                }
                KeyCode::Down => {
                    if self.cursor_line + 1 < self.lines.len() {
                        self.cursor_line += 1;
                        let len = Self::line_char_len(&self.lines[self.cursor_line]);
                        self.cursor_col = self.cursor_col.min(len);
                    }
                }
                KeyCode::Home => self.cursor_col = 0,
                KeyCode::End => self.cursor_col = Self::line_char_len(&self.lines[self.cursor_line]),
                KeyCode::Char(_) | KeyCode::Tab | KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete => {
                    self.status_msg = String::from("Solo lectura (/System protegido)");
                }
                _ => {}
            }
            return AppAction::None;
        }

        match key.code {
            KeyCode::Char(c) if !key.ctrl && !key.alt => {
                let line = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(line, self.cursor_col);
                line.insert(idx, c);
                self.cursor_col += 1;
                self.dirty = true;
            }
            KeyCode::Tab => {
                let line = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(line, self.cursor_col);
                line.insert_str(idx, "  ");
                self.cursor_col += 2;
                self.dirty = true;
            }
            KeyCode::Enter => {
                let cur = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(cur, self.cursor_col);
                let tail = cur.split_off(idx);
                self.cursor_line += 1;
                self.lines.insert(self.cursor_line, tail);
                self.cursor_col = 0;
                self.dirty = true;
            }
            KeyCode::Backspace => {
                if self.cursor_col > 0 {
                    let line = &mut self.lines[self.cursor_line];
                    let end_b = Self::char_byte_idx(line, self.cursor_col);
                    let start_b = Self::char_byte_idx(line, self.cursor_col - 1);
                    line.drain(start_b..end_b);
                    self.cursor_col -= 1;
                    self.dirty = true;
                } else if self.cursor_line > 0 {
                    let removed = self.lines.remove(self.cursor_line);
                    self.cursor_line -= 1;
                    self.cursor_col = Self::line_char_len(&self.lines[self.cursor_line]);
                    self.lines[self.cursor_line].push_str(&removed);
                    self.dirty = true;
                }
            }
            KeyCode::Delete => {
                let len = Self::line_char_len(&self.lines[self.cursor_line]);
                if self.cursor_col < len {
                    let line = &mut self.lines[self.cursor_line];
                    let start_b = Self::char_byte_idx(line, self.cursor_col);
                    let end_b = Self::char_byte_idx(line, self.cursor_col + 1);
                    line.drain(start_b..end_b);
                    self.dirty = true;
                } else if self.cursor_line + 1 < self.lines.len() {
                    let next = self.lines.remove(self.cursor_line + 1);
                    self.lines[self.cursor_line].push_str(&next);
                    self.dirty = true;
                }
            }
            KeyCode::Left => {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                } else if self.cursor_line > 0 {
                    self.cursor_line -= 1;
                    self.cursor_col = Self::line_char_len(&self.lines[self.cursor_line]);
                }
            }
            KeyCode::Right => {
                let len = Self::line_char_len(&self.lines[self.cursor_line]);
                if self.cursor_col < len {
                    self.cursor_col += 1;
                } else if self.cursor_line + 1 < self.lines.len() {
                    self.cursor_line += 1;
                    self.cursor_col = 0;
                }
            }
            KeyCode::Up => {
                if self.cursor_line > 0 {
                    self.cursor_line -= 1;
                    let len = Self::line_char_len(&self.lines[self.cursor_line]);
                    self.cursor_col = self.cursor_col.min(len);
                }
            }
            KeyCode::Down => {
                if self.cursor_line + 1 < self.lines.len() {
                    self.cursor_line += 1;
                    let len = Self::line_char_len(&self.lines[self.cursor_line]);
                    self.cursor_col = self.cursor_col.min(len);
                }
            }
            KeyCode::Home => self.cursor_col = 0,
            KeyCode::End => self.cursor_col = Self::line_char_len(&self.lines[self.cursor_line]),
            _ => {}
        }

        if self.cursor_line < self.scroll_line {
            self.scroll_line = self.cursor_line;
        } else if self.cursor_line >= self.scroll_line + 16 {
            self.scroll_line = self.cursor_line.saturating_sub(15);
        }

        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_l = self.lines.len().saturating_sub(1);
        if delta > 0 {
            self.scroll_line = (self.scroll_line + delta as usize * 3).min(max_l);
        } else if delta < 0 {
            self.scroll_line = self.scroll_line.saturating_sub((-delta) as usize * 3);
        }
    }
}
