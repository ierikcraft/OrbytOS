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
    undo_stack: Vec<(Vec<String>, usize, usize)>,
    redo_stack: Vec<(Vec<String>, usize, usize)>,
    find_open: bool,
    find_query: String,
    find_match_idx: usize,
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
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            find_open: false,
            find_query: String::new(),
            find_match_idx: 0,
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
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.find_match_idx = 0;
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

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= 64 {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push((self.lines.clone(), self.cursor_line, self.cursor_col));
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if self.is_read_only() {
            return;
        }
        let Some((lines, cl, cc)) = self.undo_stack.pop() else {
            self.status_msg = String::from("Nada que deshacer");
            return;
        };
        if self.redo_stack.len() >= 64 {
            self.redo_stack.remove(0);
        }
        self.redo_stack.push((self.lines.clone(), self.cursor_line, self.cursor_col));
        self.lines = lines;
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cursor_line = cl.min(self.lines.len().saturating_sub(1));
        self.cursor_col = cc.min(Self::line_char_len(&self.lines[self.cursor_line]));
        self.sel_anchor = None;
        self.dirty = true;
        self.scroll_line = self.scroll_line.min(self.cursor_line);
        self.status_msg = String::from("Deshacer");
    }

    fn redo(&mut self) {
        if self.is_read_only() {
            return;
        }
        let Some((lines, cl, cc)) = self.redo_stack.pop() else {
            self.status_msg = String::from("Nada que rehacer");
            return;
        };
        if self.undo_stack.len() >= 64 {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push((self.lines.clone(), self.cursor_line, self.cursor_col));
        self.lines = lines;
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cursor_line = cl.min(self.lines.len().saturating_sub(1));
        self.cursor_col = cc.min(Self::line_char_len(&self.lines[self.cursor_line]));
        self.sel_anchor = None;
        self.dirty = true;
        self.scroll_line = self.scroll_line.min(self.cursor_line);
        self.status_msg = String::from("Rehacer");
    }

    fn find_matches(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        if self.find_query.is_empty() {
            return out;
        }
        let needle = self.find_query.to_ascii_lowercase();
        let q_chars = self.find_query.chars().count();
        for (li, line) in self.lines.iter().enumerate() {
            let hay = line.to_ascii_lowercase();
            let mut from = 0usize;
            while from < hay.len() {
                let Some(pos) = hay[from..].find(&needle) else {
                    break;
                };
                let abs_b = from + pos;
                let char_col = hay[..abs_b].chars().count();
                out.push((li, char_col, q_chars));
                from = abs_b + needle.len().max(1);
            }
        }
        out
    }

    fn jump_find(&mut self, idx: usize) {
        let matches = self.find_matches();
        if matches.is_empty() {
            self.find_match_idx = 0;
            self.sel_anchor = None;
            return;
        }
        let sel = idx % matches.len();
        self.find_match_idx = sel;
        let (line_i, col_start, q_chars) = matches[sel];
        self.sel_anchor = Some((line_i, col_start));
        self.cursor_line = line_i;
        self.cursor_col = col_start + q_chars;
        if self.cursor_line < self.scroll_line {
            self.scroll_line = self.cursor_line;
        } else if self.cursor_line >= self.scroll_line + 14 {
            self.scroll_line = self.cursor_line.saturating_sub(12);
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
                self.push_undo();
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
        self.push_undo();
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

    fn editor_text_y(&self, rect: Rect) -> i32 {
        rect.y + 38 + if self.find_open { 42 } else { 14 }
    }

    fn hit_pos(&self, rect: Rect, mx: i32, my: i32) -> (usize, usize) {
        let ed_x = rect.x + 152 + 1;
        let text_y = self.editor_text_y(rect);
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
        let text_y = self.editor_text_y(rect);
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
        canvas.fill_rect(
            rect.x + sidebar_w + 1,
            rect.y,
            rect.w - sidebar_w - 1,
            rect.h,
            theme.window_bg,
        );
        crate::widgets::draw_vibrant_sidebar(canvas, Rect::new(rect.x, rect.y, sidebar_w, rect.h), theme);

        // "+ Nueva nota" pill button
        let new_btn_w = sidebar_w - 24;
        crate::widgets::draw_button(
            canvas,
            Rect::new(rect.x + 12, rect.y + 12, new_btn_w, 28),
            "+ Nueva nota",
            crate::widgets::ButtonStyle::Primary,
            false,
            theme,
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
            let label = path.rsplit('/').next().unwrap_or(path);
            crate::widgets::draw_sidebar_item(
                canvas,
                Rect::new(rect.x + 8, iy, sidebar_w - 16, 26),
                label,
                None,
                None,
                selected,
                theme,
            );
        }

        // Right editor header
        let ed_x = rect.x + sidebar_w + 1;
        let ed_w = rect.w - sidebar_w - 1;
        let hdr_h = 38;
        canvas.fill_rect(ed_x, rect.y + hdr_h, ed_w, 1, theme.divider);

        let save_w = 88;
        let save_x = ed_x + ed_w - save_w - 12;
        crate::widgets::draw_button(
            canvas,
            Rect::new(save_x, rect.y + 7, save_w, 24),
            "Guardar",
            if self.dirty { crate::widgets::ButtonStyle::Primary } else { crate::widgets::ButtonStyle::Secondary },
            false,
            theme,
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

        // Find bar (Ctrl+F)
        if self.find_open {
            let fb_y = rect.y + hdr_h + 1;
            canvas.fill_rect(ed_x, fb_y, ed_w, 30, theme.surface_elevated);
            canvas.fill_rect(ed_x, fb_y + 30, ed_w, 1, theme.divider);
            draw_text(canvas, ed_x + 12, fb_y + 8, "Buscar:", FontStyle::Ui12, theme.text_secondary);
            let qbox = Rect::new(ed_x + 68, fb_y + 4, (ed_w - 220).max(80), 22);
            fill_rounded_rect(canvas, qbox.x, qbox.y, qbox.w, qbox.h, 5, theme.window_bg);
            stroke_rounded_rect(canvas, qbox.x, qbox.y, qbox.w, qbox.h, 5, theme.accent);
            draw_text_clipped(
                canvas,
                qbox.x + 8,
                qbox.y + 4,
                qbox.w - 14,
                &self.find_query,
                FontStyle::Ui12,
                theme.text_primary,
            );

            let matches = self.find_matches();
            let cnt_lbl = if self.find_query.is_empty() || matches.is_empty() {
                String::from("0/0")
            } else {
                format!("{}/{}", (self.find_match_idx % matches.len()) + 1, matches.len())
            };
            draw_text(canvas, ed_x + ed_w - 140, fb_y + 8, &cnt_lbl, FontStyle::Ui12, theme.text_muted);

            let next_r = Rect::new(ed_x + ed_w - 92, fb_y + 4, 52, 22);
            fill_rounded_rect(canvas, next_r.x, next_r.y, next_r.w, next_r.h, 5, theme.window_bg);
            stroke_rounded_rect(canvas, next_r.x, next_r.y, next_r.w, next_r.h, 5, theme.divider);
            draw_text(canvas, next_r.x + 12, next_r.y + 4, "Sig.", FontStyle::Ui12, theme.text_primary);

            let x_r = Rect::new(ed_x + ed_w - 34, fb_y + 4, 22, 22);
            fill_rounded_rect(canvas, x_r.x, x_r.y, x_r.w, x_r.h, 5, theme.window_bg);
            draw_text(canvas, x_r.x + 7, x_r.y + 4, "x", FontStyle::Ui12, theme.text_secondary);
        }

        // Editor body (scrollable monospace lines)
        let pad_x = 14;
        let text_y = self.editor_text_y(rect);
        let line_h = FontStyle::Mono14.line_height() + 4;
        let visible_lines = ((rect.bottom() - text_y - 28) / line_h).max(1) as usize;

        let sel = self.sel_range();
        let clip_y = rect.y + hdr_h + if self.find_open { 32 } else { 1 };
        let clip_h = (rect.bottom() - 24 - clip_y).max(20);
        canvas.push_clip(Rect::new(ed_x, clip_y, ed_w, clip_h));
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

        if self.find_open && my >= rect.y + 39 && my < rect.y + 70 {
            let next_r = Rect::new(ed_x + ed_w - 92, rect.y + 43, 52, 22);
            let x_r = Rect::new(ed_x + ed_w - 34, rect.y + 43, 22, 22);
            if x_r.contains(mx, my) {
                self.find_open = false;
            } else if next_r.contains(mx, my) {
                let next_i = self.find_match_idx.wrapping_add(1);
                self.jump_find(next_i);
            }
            return AppAction::None;
        }

        // Click inside editor text to move caret
        let text_y = self.editor_text_y(rect);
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
        if key.ctrl && matches!(key.code, KeyCode::Char('f') | KeyCode::Char('F')) {
            self.find_open = !self.find_open;
            self.find_match_idx = 0;
            if self.find_open && !self.find_query.is_empty() {
                self.jump_find(0);
            }
            return AppAction::None;
        }
        if key.ctrl && !key.shift && matches!(key.code, KeyCode::Char('z') | KeyCode::Char('Z')) {
            self.undo();
            return AppAction::None;
        }
        if key.ctrl
            && (matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y'))
                || (key.shift && matches!(key.code, KeyCode::Char('z') | KeyCode::Char('Z'))))
        {
            self.redo();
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

        if self.find_open {
            match key.code {
                KeyCode::Escape => {
                    self.find_open = false;
                    return AppAction::None;
                }
                KeyCode::Backspace => {
                    self.find_query.pop();
                    self.find_match_idx = 0;
                    self.jump_find(0);
                    return AppAction::None;
                }
                KeyCode::Enter => {
                    let next_i = self.find_match_idx.wrapping_add(1);
                    self.jump_find(next_i);
                    return AppAction::None;
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                    if self.find_query.len() < 48 {
                        self.find_query.push(c);
                        self.find_match_idx = 0;
                        self.jump_find(0);
                    }
                    return AppAction::None;
                }
                _ => {}
            }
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
        } else if !self.is_read_only()
            && !key.ctrl
            && matches!(key.code, KeyCode::Char(_) | KeyCode::Tab | KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete)
        {
            if self.has_selection() {
                self.push_undo();
                if self.delete_selection() && matches!(key.code, KeyCode::Backspace | KeyCode::Delete) {
                    return AppAction::None;
                }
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
                if !self.sel_anchor.is_some() {
                    self.push_undo();
                }
                let line = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(line, self.cursor_col);
                line.insert(idx, c);
                self.cursor_col += 1;
                self.dirty = true;
            }
            KeyCode::Tab => {
                self.push_undo();
                let line = &mut self.lines[self.cursor_line];
                let idx = Self::char_byte_idx(line, self.cursor_col);
                line.insert_str(idx, "  ");
                self.cursor_col += 2;
                self.dirty = true;
            }
            KeyCode::Enter => {
                self.push_undo();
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
                    self.push_undo();
                    let line = &mut self.lines[self.cursor_line];
                    let end_b = Self::char_byte_idx(line, self.cursor_col);
                    let start_b = Self::char_byte_idx(line, self.cursor_col - 1);
                    line.drain(start_b..end_b);
                    self.cursor_col -= 1;
                    self.dirty = true;
                } else if self.cursor_line > 0 {
                    self.push_undo();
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
                    self.push_undo();
                    let line = &mut self.lines[self.cursor_line];
                    let start_b = Self::char_byte_idx(line, self.cursor_col);
                    let end_b = Self::char_byte_idx(line, self.cursor_col + 1);
                    line.drain(start_b..end_b);
                    self.dirty = true;
                } else if self.cursor_line + 1 < self.lines.len() {
                    self.push_undo();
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
