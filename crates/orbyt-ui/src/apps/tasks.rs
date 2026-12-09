use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_line_aa, fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::{AppAction, AppContext};
use crate::theme::{Theme, ThemeMode};

const TASKS_PATH: &str = "/Users/orbyt/tasks.txt";

#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskFilter {
    All,
    Pending,
    Priority,
    Done,
}

#[derive(Clone)]
struct TaskItem {
    title: String,
    done: bool,
    high_priority: bool,
}

pub struct TasksApp {
    filter: TaskFilter,
    items: Vec<TaskItem>,
    input: String,
    input_focused: bool,
    scroll: usize,
}

impl TasksApp {
    pub fn new() -> Self {
        let mut app = Self {
            filter: TaskFilter::All,
            items: Vec::new(),
            input: String::new(),
            input_focused: true,
            scroll: 0,
        };
        app.load();
        app
    }

    fn load(&mut self) {
        self.items.clear();
        if let Ok(raw) = fs::read_to_string(TASKS_PATH) {
            for line in raw.lines() {
                let mut parts = line.splitn(3, '|');
                if let (Some(d), Some(p), Some(title)) = (parts.next(), parts.next(), parts.next()) {
                    let t = title.trim();
                    if !t.is_empty() {
                        self.items.push(TaskItem {
                            title: String::from(t),
                            done: d == "1",
                            high_priority: p == "1",
                        });
                    }
                }
            }
        }
    }

    fn save(&self) {
        let mut out = String::new();
        for item in &self.items {
            out.push_str(&format!(
                "{}|{}|{}\n",
                if item.done { "1" } else { "0" },
                if item.high_priority { "1" } else { "0" },
                item.title
            ));
        }
        let _ = fs::write_file(TASKS_PATH, out.as_bytes());
    }

    fn filtered_indices(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| match self.filter {
                TaskFilter::All => true,
                TaskFilter::Pending => !item.done,
                TaskFilter::Priority => item.high_priority && !item.done,
                TaskFilter::Done => item.done,
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn count_for(&self, f: TaskFilter) -> usize {
        self.items
            .iter()
            .filter(|item| match f {
                TaskFilter::All => true,
                TaskFilter::Pending => !item.done,
                TaskFilter::Priority => item.high_priority && !item.done,
                TaskFilter::Done => item.done,
            })
            .count()
    }

    fn add_task(&mut self) {
        let clean = self.input.trim().to_string();
        if clean.is_empty() {
            return;
        }
        self.items.push(TaskItem {
            title: clean,
            done: false,
            high_priority: self.filter == TaskFilter::Priority,
        });
        self.input.clear();
        self.save();
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let side_w = 166;
        let main_x = rect.x + side_w;
        let main_w = (rect.w - side_w).max(200);

        canvas.fill_rect(rect.x, rect.y, side_w, rect.h, theme.sidebar_bg);
        canvas.fill_rect(main_x, rect.y, main_w, rect.h, theme.window_bg);
        canvas.fill_rect(main_x, rect.y, 1, rect.h, theme.divider);

        draw_text(canvas, rect.x + 14, rect.y + 14, "Listas", FontStyle::Ui12, theme.text_muted);

        let cats = [
            (TaskFilter::All, "Todas", Color::rgb(46, 134, 255)),
            (TaskFilter::Pending, "Pendientes", Color::rgb(245, 162, 34)),
            (TaskFilter::Priority, "Prioritarias", Color::rgb(242, 74, 68)),
            (TaskFilter::Done, "Completadas", Color::rgb(42, 194, 130)),
        ];

        let mut cy = rect.y + 38;
        for &(f, lbl, dot_c) in &cats {
            let active = self.filter == f;
            let row_r = Rect::new(rect.x + 8, cy, side_w - 16, 32);
            if active {
                fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, theme.accent);
            }
            fill_circle_aa(
                canvas,
                row_r.x + 14,
                row_r.y + 16,
                5,
                if active { Color::WHITE } else { dot_c },
            );
            draw_text(
                canvas,
                row_r.x + 26,
                row_r.y + 8,
                lbl,
                FontStyle::Ui14,
                if active { Color::WHITE } else { theme.text_primary },
            );
            let cnt = format!("{}", self.count_for(f));
            let (cw, _) = measure_text(&cnt, FontStyle::Ui12);
            draw_text(
                canvas,
                row_r.right() - cw - 10,
                row_r.y + 9,
                &cnt,
                FontStyle::Ui12,
                if active { Color::rgba(255, 255, 255, 220) } else { theme.text_muted },
            );
            cy += 38;
        }

        // Main panel header
        let hdr = match self.filter {
            TaskFilter::All => "Todas las tareas",
            TaskFilter::Pending => "Tareas pendientes",
            TaskFilter::Priority => "Alta prioridad",
            TaskFilter::Done => "Completadas",
        };
        draw_text(canvas, main_x + 20, rect.y + 16, hdr, FontStyle::Ui14Bold, theme.text_primary);
        let indices = self.filtered_indices();
        let sub = format!("{} elementos", indices.len());
        let (sw, _) = measure_text(&sub, FontStyle::Ui12);
        draw_text(canvas, rect.right() - sw - 20, rect.y + 18, &sub, FontStyle::Ui12, theme.text_muted);
        canvas.fill_rect(main_x + 18, rect.y + 44, main_w - 36, 1, theme.divider);

        // Task list
        let visible = ((rect.h - 112) / 42).max(1) as usize;
        let mut ry = rect.y + 54;
        if indices.is_empty() {
            draw_text(canvas, main_x + 20, ry + 14, "No hay tareas en esta categoría.", FontStyle::Ui14, theme.text_muted);
        } else {
            for &idx in indices.iter().skip(self.scroll).take(visible) {
                let item = &self.items[idx];
                let row_r = Rect::new(main_x + 18, ry, main_w - 36, 36);
                let row_bg = if theme.mode == ThemeMode::Dark {
                    Color::rgb(35, 38, 46)
                } else {
                    Color::rgb(244, 246, 250)
                };
                fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 8, row_bg);
                stroke_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 8, theme.divider);

                // Checkbox circle
                let cbx = row_r.x + 18;
                let cby = row_r.y + 18;
                if item.done {
                    fill_circle_aa(canvas, cbx, cby, 8, theme.accent);
                    draw_line_aa(canvas, cbx - 4, cby, cbx - 1, cby + 3, 20, Color::WHITE);
                    draw_line_aa(canvas, cbx - 1, cby + 3, cbx + 4, cby - 3, 20, Color::WHITE);
                } else {
                    fill_circle_aa(canvas, cbx, cby, 8, theme.divider);
                    fill_circle_aa(canvas, cbx, cby, 6, row_bg);
                }

                let text_col = if item.done { theme.text_muted } else { theme.text_primary };
                draw_text_clipped(
                    canvas,
                    row_r.x + 36,
                    row_r.y + 10,
                    row_r.w - 92,
                    &item.title,
                    FontStyle::Ui14,
                    text_col,
                );

                // Priority toggle button
                let pr_x = row_r.right() - 48;
                let pr_bg = if item.high_priority {
                    Color::rgb(242, 74, 68).with_alpha(45)
                } else {
                    theme.surface_elevated
                };
                fill_rounded_rect(canvas, pr_x, row_r.y + 7, 20, 22, 5, pr_bg);
                draw_text(
                    canvas,
                    pr_x + 8,
                    row_r.y + 10,
                    "!",
                    FontStyle::Ui12,
                    if item.high_priority { Color::rgb(245, 92, 82) } else { theme.text_muted },
                );

                // Delete X button
                draw_text(canvas, row_r.right() - 20, row_r.y + 9, "×", FontStyle::Ui14, theme.text_muted);

                ry += 42;
            }
        }

        // Bottom Add Input Bar
        let bar_y = rect.bottom() - 46;
        let add_w = 78;
        let in_x = main_x + 18;
        let in_w = main_w - 36 - add_w - 8;
        fill_rounded_rect(canvas, in_x, bar_y, in_w, 30, 8, theme.surface_elevated);
        stroke_rounded_rect(
            canvas,
            in_x,
            bar_y,
            in_w,
            30,
            8,
            if self.input_focused { theme.accent } else { theme.divider },
        );
        if self.input.is_empty() {
            draw_text_clipped(canvas, in_x + 10, bar_y + 7, in_w - 20, "Escribir nueva tarea y pulsar Enter...", FontStyle::Ui12, theme.text_muted);
        } else {
            draw_text_clipped(canvas, in_x + 10, bar_y + 7, in_w - 20, &self.input, FontStyle::Ui14, theme.text_primary);
        }
        if self.input_focused && ctx.cursor_blink_on {
            let cw = measure_text(&self.input, FontStyle::Ui14).0.min(in_w - 20);
            canvas.fill_rect(in_x + 10 + cw + 1, bar_y + 6, 2, 18, theme.accent);
        }

        let btn_x = in_x + in_w + 8;
        fill_rounded_rect(canvas, btn_x, bar_y, add_w, 30, 8, theme.accent);
        let (aw, _) = measure_text("+ Añadir", FontStyle::Ui12);
        draw_text(canvas, btn_x + (add_w - aw) / 2, bar_y + 8, "+ Añadir", FontStyle::Ui12, Color::WHITE);
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let side_w = 166;
        let main_x = rect.x + side_w;
        let main_w = (rect.w - side_w).max(200);

        if mx < main_x {
            let cats = [TaskFilter::All, TaskFilter::Pending, TaskFilter::Priority, TaskFilter::Done];
            let mut cy = rect.y + 38;
            for f in cats {
                if my >= cy && my < cy + 32 {
                    self.filter = f;
                    self.scroll = 0;
                    return AppAction::None;
                }
                cy += 38;
            }
            return AppAction::None;
        }

        let bar_y = rect.bottom() - 46;
        let add_w = 78;
        let in_x = main_x + 18;
        let in_w = main_w - 36 - add_w - 8;
        if my >= bar_y && my <= bar_y + 30 {
            if mx >= in_x + in_w + 8 {
                self.add_task();
            } else {
                self.input_focused = true;
            }
            return AppAction::None;
        }

        let visible = ((rect.h - 112) / 42).max(1) as usize;
        let indices = self.filtered_indices();
        let mut ry = rect.y + 54;
        for &idx in indices.iter().skip(self.scroll).take(visible) {
            let row_r = Rect::new(main_x + 18, ry, main_w - 36, 36);
            if row_r.contains(mx, my) {
                if mx >= row_r.right() - 26 {
                    self.items.remove(idx);
                    self.save();
                } else if mx >= row_r.right() - 52 {
                    self.items[idx].high_priority = !self.items[idx].high_priority;
                    self.save();
                } else {
                    self.items[idx].done = !self.items[idx].done;
                    self.save();
                }
                return AppAction::None;
            }
            ry += 42;
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Enter => self.add_task(),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
            }
            KeyCode::Down => {
                let max_off = self.filtered_indices().len().saturating_sub(5);
                if self.scroll < max_off {
                    self.scroll += 1;
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && self.input.len() < 56 => {
                if !c.is_control() && c != '|' {
                    self.input.push(c);
                }
            }
            _ => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_off = self.filtered_indices().len().saturating_sub(5);
        if delta > 0 {
            self.scroll = (self.scroll + delta as usize).min(max_off);
        } else if delta < 0 {
            self.scroll = self.scroll.saturating_sub((-delta) as usize);
        }
    }
}
